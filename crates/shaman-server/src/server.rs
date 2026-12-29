use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use axum::{
    Json,
    body::to_bytes,
    extract::{
        DefaultBodyLimit, Path as AxumPath, Query, Request, State, rejection::QueryRejection,
    },
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{self, AUTHORIZATION},
    },
    response::{IntoResponse, Response, sse::Event, sse::Sse},
};
use futures_util::{StreamExt, stream};
use serde::de::DeserializeOwned;
use tokio::{
    net::TcpListener,
    sync::{broadcast, oneshot, watch},
    task::JoinHandle,
    time::{Duration, Instant},
};
use uuid::Uuid;

use crate::RuntimeConfig;
use crate::broker::{self, BrokerAccess, BrokerTools};
use crate::build_identity;
use crate::errands::{DEFAULT_ERRAND_TIMEOUT, DEFAULT_WORKTREE_NAMING_TIMEOUT, ErrandRunner};
use crate::model_catalog::{CatalogMemory, ModelCatalogService};
use crate::protocol::{
    AUTHOR_HEADER, Activity, AdmitPromptRequest, AgentSelection, Author, CloneWorkspaceRequest,
    ClonedWorkspace, CompactSessionRequest, CreateSessionRequest, FILE_CHANGE_DIFFS_PATH,
    InsightsQuery, InterruptOutcome, IssueInviteRequest, LANDING_MEMORY_EVENT, LANDING_MEMORY_PATH,
    LandingMemory, LifecycleState, ListDirectoryRequest, ListenerState, MAX_USAGE_METRICS_BUCKETS,
    MAX_USAGE_METRICS_TOP_SESSIONS, MODEL_CATALOG_EVENT, Message, MessageId, MessageRole,
    MessageStatus, ModelCatalog, MoveSessionRequest, ONBOARDED_EVENT, PROMPT_ADMISSION_HEADER,
    PROTOCOL_VERSION, Peer, ProbeRemoteQuery, RELAYS_EVENT, RedeemInviteRequest, RelayListing,
    Remote, RemoteHealth, RemoteStatus, ResolveWorkspaceRequest, RuntimeDescriptor,
    SERVER_SHUTDOWN_EVENT, SERVING_DIRECT_ADDRESSES_EVENT, SERVING_LISTENER_EVENT,
    SESSION_CATALOG_SNAPSHOT_EVENT, SESSION_CATALOG_UPDATED_EVENT, SESSION_ERROR_CODE_HEADER,
    SESSION_READING_PATH, SESSION_SNAPSHOT_EVENT, SESSION_UPDATED_EVENT, SETTINGS_SNAPSHOT_EVENT,
    SKILL_CATALOG_UPDATED_EVENT, SUBAGENT_TREE_SNAPSHOT_EVENT, SUBAGENT_TREE_UPDATED_EVENT,
    ServerIdentity, ServerShutdown, SessionCatalogRevision, SessionChange, SessionError,
    SessionErrorCode, SessionId, SessionReadingQuery, SessionRevision, SessionTitleProposal,
    SessionTitleProposalOffer, SessionUpdate, SetRemoteIconRequest, SetSessionIconRequest,
    SetSessionTitleRequest, SetWorkspaceDescriptionRequest, SetWorkspaceIconRequest,
    SettingMutation, SettingsSnapshot, SettleSessionRequest, ShutdownReason, SkillCatalog,
    SkillCatalogRequest, SubagentTreeRevision, SubagentTreeUpdate, TurnId,
    UpdateAgentSelectionRequest, UpdateApprovalPostureRequest, UsageMetricsQuery,
    ViewSessionRequest, WORKSPACE_LISTING_EVENT, WorkspaceListing, WorkspaceListingRevision,
};
use crate::provider::{
    ContextBreakdownError, ProviderOrchestrator, ProviderRegistry, ProviderRuntime,
    ProviderUpdateGate, built_in_runtimes, wait_for_shutdown,
};
use crate::route_table::Routes;
use crate::runtime::{protect_current_user_file, publish_runtime_file};
pub use crate::serving::{
    BoundServingConnection, DirectQuicListenerGuard, DirectQuicServerHook, ForwardingWarning,
    OpenUdpListener, ServingConnectionCut, ServingPeerActivityGuard, ServingTransportSeam,
    UdpListenerState, VerifiedPeerFacts,
};
use crate::serving::{ForgedAuthor, ServingController};
use crate::sessions::{
    AgentSelectionMutationError, ApprovalPostureMutationError, CompactSessionError,
    DeleteSessionError, Derivation, InsightsRefusal, PastCeiling, PeerSelection,
    PromptMutationError, ProposalRefusal, SessionCatalogFeed, SessionFeed, SessionStore,
    SetIconError, SetTitleError, SetWorkspaceDescriptionError, SetWorkspaceIconError, StoreOutcome,
    UsageMetricsRefusal,
};
use crate::settings::{ConfigDocuments, SettingsMutationError};
use crate::skill_catalog::{SkillCatalogError, SkillCatalogService};
use crate::storage::{StorageRepository, StorageSink, StorageWriter};

mod attachments;
mod brokered;
mod connections;
mod cutoff;
mod election;
mod forge;
mod git_actions;
mod identity;
mod interactive_pairing;
mod issues;
mod landing_memory;
mod network_topology;
mod older_peers;
pub(crate) mod operations;
mod providers;
mod pull_request_tools;
mod pull_request_watches;
mod pull_requests;
mod reads_apart;
mod reclaim;
mod references;
mod registry_standing;
mod relays;
mod root_directories;
mod root_discovery;
mod serve;
mod signals;
mod updates;
mod visuals;
mod workflow_tools;
mod workflow_watches;
mod wsl;

pub(crate) use git_actions::{AgentPullRequest, ForAgent, GitActions};
pub(crate) use pull_request_tools::{PullRequestRefusal, Within};
pub(crate) use pull_requests::{PullRequests, WatchRefusal};

use operations::{
    AgentSelectionRefusal, AnswerRefusal, CloneRefusal, DescriptionRefusal, InterruptRefusal,
    MoveRefusal, PromotionRefusal, PromptRefusal, SessionOperations, SettingChanged, SettleRefusal,
};

pub use crate::clock::{ManualClock, ServerClock};
pub use crate::pairing::{DirectProxies, PairingProtocol};
pub use crate::serving::wsl::{
    WINDOWS_HOST_PORT_END, WINDOWS_HOST_PORT_START, WSL_DISTRO_PORT_END, WSL_DISTRO_PORT_START,
    WslPortScope, WslServingState,
};
pub use cutoff::{CUT_OFF_EXIT_STATUS, CUTOFF_MARGIN, ProcessCutoff};
pub use signals::ShutdownSignals;

pub type ServerConfig = RuntimeConfig;

/// The most of a request's body the Session API's routes read — as much as
/// axum reads by default — save the Attachment upload route, which reads its
/// own [`crate::attachments::UPLOAD_BODY_LIMIT`]. A request carried to a
/// Remote is read no further than the route it names there reads it.
pub(crate) const COMMAND_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// What the Attachment upload route answers a body past what it reads with.
pub(crate) fn attachment_too_large_response() -> Response {
    attachments::upload_refusal_response(&crate::attachments::UploadRefusal::TooLarge {
        byte_length: None,
    })
}

/// How much a Server keeping Remotes in view for what its Sidekicks are owed
/// there takes on, so no Remote — nor many — can have it follow without
/// bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemoteFollowLimits {
    /// How many trees of one Remote's Sessions are followed at once.
    pub trees_per_remote: usize,
    /// How many trees of Remotes' Sessions are followed at once, across
    /// every Remote.
    pub trees_overall: usize,
}

impl Default for RemoteFollowLimits {
    fn default() -> Self {
        Self {
            trees_per_remote: 16,
            trees_overall: 64,
        }
    }
}

/// How often a running Server looks, by default, to see that it still stands
/// for its Channel. A look is a status query on one open file and a read of
/// the small runtime descriptor, so it costs next to nothing; the interval
/// only bounds how long a Server whose state directory was removed lingers.
pub const STATE_DIR_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// How long, by default, a Server's stop may take to let go gracefully of all
/// it can abandon — the requests in flight, the Serving listener, and its
/// Providers — before it is cut short. Letting the Providers go takes the
/// longest: each Provider Session is waited on for up to the Provider stop
/// timeout to wind down, and then each runtime for up to that again to stop
/// its processes, 4s in all at the 2s default, with the Turns they settle
/// written meanwhile. Ten seconds leaves that more than twice over, so only a
/// stop held up by something that would never finish reaches it.
pub const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(10);

/// How long past its deadline, by default, a Server's stop may still take
/// over the steps it never skips: flushing storage, settling its Manual
/// stop's record, and removing its runtime descriptor. A flush takes
/// milliseconds; one still running five seconds on — a busy database's whole
/// wait for its lock — has storage that does not answer.
pub const SHUTDOWN_OVERRUN: Duration = Duration::from_secs(5);

/// Shared injectable visual preview browser runner for [`ServerTimings`].
#[derive(Clone)]
pub struct SharedVisualPreviewRunner(pub Arc<dyn crate::visual_preview::VisualPreviewRunner>);

impl std::fmt::Debug for SharedVisualPreviewRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedVisualPreviewRunner(..)")
    }
}

/// Shared injectable low-data / metered network policy probe for [`ServerTimings`].
#[derive(Clone)]
pub struct SharedNetworkPolicyProbe(pub Arc<dyn crate::preview_browser::NetworkPolicyProbe>);

impl std::fmt::Debug for SharedNetworkPolicyProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedNetworkPolicyProbe(..)")
    }
}

/// Shared injectable managed preview browser manager for [`ServerTimings`].
#[derive(Clone)]
pub struct SharedPreviewBrowserManager(pub crate::preview_browser::PreviewBrowserManager);

impl std::fmt::Debug for SharedPreviewBrowserManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedPreviewBrowserManager(..)")
    }
}

/// Shared injectable passive Tailscale status provider for [`ServerTimings`] (`#1288`).
#[derive(Clone)]
pub struct SharedTailscaleStatusProvider(pub Arc<dyn crate::tailscale::TailscaleStatusProvider>);

impl std::fmt::Debug for SharedTailscaleStatusProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedTailscaleStatusProvider(..)")
    }
}

/// Shared injectable passive Tailscale route/tunnel inspector for
/// [`ServerTimings`] (`#1289`).
#[derive(Clone)]
pub struct SharedTailscaleRouteInspector(pub Arc<dyn crate::tailscale::TailscaleRouteInspector>);

impl std::fmt::Debug for SharedTailscaleRouteInspector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedTailscaleRouteInspector(..)")
    }
}

/// Shared injectable wall+monotonic clock for server-level wake detection
/// independent of LAN discovery (`#1288`).
#[derive(Clone)]
pub struct SharedWakeClock(
    pub Arc<dyn Fn() -> (std::time::SystemTime, std::time::Instant) + Send + Sync>,
);

impl std::fmt::Debug for SharedWakeClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedWakeClock(..)")
    }
}

/// Wall-clock intervals the server schedules against; injectable so tests can
/// observe periodic behavior without waiting out production-scale delays.
#[derive(Clone, Debug)]
pub struct ServerTimings {
    pub invite_review_ttl: Duration,
    pub sse_keepalive_interval: Duration,
    /// Interval between local loopback connectivity SSE delivery heartbeats
    /// (`GET /v1/pairing/connectivity/events`, `#1280`). Confirms stream
    /// continuity only; says nothing about any peer.
    pub local_connectivity_heartbeat_interval: Duration,
    /// Interval between remote topology reporting heartbeats on
    /// `GET /v1/network/topology/events` (`#1250`, `#1296`). Confirms delivery
    /// continuity only; never refreshes path validation or peer response ages.
    pub remote_topology_heartbeat_interval: Duration,
    /// Interval between routine authorised remote latency refreshes from
    /// existing available evidence on `GET /v1/network/topology/events`
    /// (`#1250`, `#1252`, `#1299`). Never triggers probes or wakeups.
    pub remote_topology_latency_refresh_interval: Duration,
    /// Maximum retention window for remotely obtained connectivity history on
    /// the viewer (`15 min` default; `#1252`, `#1299`).
    pub remote_topology_history_ttl: Duration,
    /// Silence window before a reporter's retained observation is marked stale
    /// and its live connection claims are withdrawn (`#1250`, `#1296`).
    pub remote_topology_stale_after: Duration,
    /// Expiry deadline from last valid progress (including time before
    /// staleness) after which stale remote evidence is removed (`#1250`,
    /// `#1296`).
    pub remote_topology_expire_after: Duration,
    /// Stagger delay step between initial remote topology subscriptions across
    /// multiple connected reporters (`#1250`, `#1296`).
    pub remote_topology_stagger_step: Duration,
    /// Ceiling on total initial-subscription stagger delay across reporters
    /// (`#1250`, `#1296`).
    pub remote_topology_max_stagger_delay: Duration,
    /// Sustained per-reporter observation traffic budget in bytes/sec excluding
    /// initial snapshots (default `4 KiB/s`; `#1250`, `#1296`).
    pub remote_topology_reporter_bytes_per_sec: u64,
    /// Bounded per-reporter burst allowance in bytes (default `8 KiB`; `#1296`).
    pub remote_topology_reporter_burst_bytes: u64,
    /// Sustained per-viewer observation traffic budget across all reporters in
    /// bytes/sec excluding initial snapshots (default `32 KiB/s`; `#1250`,
    /// `#1296`).
    pub remote_topology_viewer_bytes_per_sec: u64,
    /// Bounded per-viewer burst allowance in bytes (default `64 KiB`; `#1296`).
    pub remote_topology_viewer_burst_bytes: u64,
    /// Bounded periodic cadence for passive local Tailscale status collection,
    /// shared independently of network map visibility (`#1288`).
    pub tailscale_refresh_interval: Duration,
    /// Freshness window for a local Tailscale status sample before derived
    /// address matches become stale and are cleared (`#1288`).
    pub tailscale_sample_ttl: Duration,
    /// Optional injectable Tailscale status provider for deterministic tests.
    /// When `None`, production uses [`crate::tailscale::SystemTailscaleProvider`].
    pub tailscale_provider: Option<SharedTailscaleStatusProvider>,
    /// Optional injectable passive Tailscale tunnel/route inspector for
    /// deterministic tests (`#1289`). When `None`, production uses
    /// [`crate::tailscale::SystemTailscaleRouteInspector`].
    pub tailscale_route_inspector: Option<SharedTailscaleRouteInspector>,
    /// Poll interval for server-level wake detection feeding passive Tailscale
    /// invalidation independently of `enable_lan_discovery` (`#1288`).
    pub tailscale_wake_poll_interval: Duration,
    /// Optional injectable `(SystemTime, Instant)` wake clock for deterministic
    /// wake-invalidation tests (`#1288`).
    pub tailscale_wake_clock: Option<SharedWakeClock>,
    /// Lifetime of a temporary opaque connection detail reference issued on
    /// `GET /v1/network/topology/events` (default `60 s`; `#1298`).
    pub remote_topology_detail_ref_ttl: Duration,
    pub checkout_observation_interval: Duration,
    /// How long after a discovery of the Repositories within the Workspace
    /// Roots finished the Workspace listings that follow reuse it before one
    /// has them discovered again behind its answer, so listing stays cheap
    /// while a Repository cloned by hand is still listed within moments.
    pub root_discovery_memo: Duration,
    /// The longest a change of the Roots, a Clone, or the Server's start
    /// waits on a discovery of the Workspace Roots before going on without
    /// it, so a Root on a mount gone quiet holds nothing up; the longest the
    /// start then waits on reading where each Workspace Registry entry is
    /// presented; and how long such a reading may go unanswered before its
    /// entry is listed as unavailable. A Workspace listing waits on neither
    /// (ADR 0052). It is also the longest a Client opening with no directory
    /// of its own is kept waiting on the Workspaces worked in, and again on
    /// reading the directory it falls back on.
    pub root_discovery_wait: Duration,
    /// Maximum time spent resolving all references on one prompt.
    pub reference_lookup_timeout: Duration,
    /// The longest a look for the ACP Providers installed on this machine
    /// is waited on before what was found before stands, so a `PATH`
    /// directory on a mount gone quiet holds up no read of the Providers. A
    /// look still unanswered is waited on again by the next, rather than
    /// begun once more.
    pub provider_detection_timeout: Duration,
    /// Delay after startup Workspace discovery before the first Reclaim pass.
    pub worktree_reclaim_startup_delay: Duration,
    /// Cadence of later automatic Reclaim passes.
    pub worktree_reclaim_interval: Duration,
    /// How long one day of the Reclaim threshold lasts. A Session held
    /// Monitoring by a live Watch cannot be backdated past the threshold,
    /// since no Watch survives the restart that would read the backdated
    /// row, so tests shorten the day instead.
    pub worktree_reclaim_day: Duration,
    /// How long a Reclaim pass waits on reading one Workspace Registry
    /// entry's Repository before passing over it for that pass, so a
    /// directory that does not answer — a network filesystem gone silent,
    /// say — holds up no other Repository's Reclaim.
    pub worktree_reclaim_registry_read_timeout: Duration,
    pub checkout_skill_timeout: Duration,
    /// How long an accepted shutdown keeps health and existing streams
    /// available so the final authenticated intent can reach clients before
    /// graceful transport closure.
    pub shutdown_grace: Duration,
    /// How long, once a stop has begun, a request a Peer is still sending has
    /// to arrive whole before it is given up, so that a Peer that has gone
    /// midway through one does not hold the stop up.
    pub peer_request_arrival_grace: Duration,
    /// How long a Server's stop, from when it is accepted, may take to let
    /// go gracefully of all it can abandon: the requests in flight, the
    /// Serving listener, and the Providers. A stop that has not by then is
    /// cut short — every connection cut, every Provider process tree killed
    /// — and goes on to the steps it never skips. See `start` for the order.
    pub shutdown_deadline: Duration,
    /// How long past `shutdown_deadline` a stop may still take over the
    /// steps it never skips: flushing storage, settling its Manual stop's
    /// record, and removing its runtime descriptor. The election lock is let
    /// go by then however each has gone, so a stop accepted ends within
    /// `shutdown_deadline` and this together.
    pub shutdown_overrun: Duration,
    /// How long past its deadline and overrun the process of a `shaman
    /// __server` stop may run before its [`ProcessCutoff`] ends it, and how
    /// long such a process whose Server has stopped may take to report how
    /// the stop went, flush its Log and exit. Kept by the process, not the
    /// Server: a Server run in another process is never cut off.
    pub shutdown_cutoff_margin: Duration,
    /// How long an Errand may take before Shaman stops waiting on it.
    pub errand_timeout: Duration,
    /// How long making a new Managed Worktree waits on the Errand naming it
    /// before the name its Prompt or Title gave it stands.
    pub worktree_naming_timeout: Duration,
    /// How long a Provider Session Shaman stops is waited on to wind down, and
    /// then, as the Server stops, how long each Provider runtime is waited on
    /// to stop every process it launched. A runtime still waiting on one when
    /// its wait ends takes it down along with everything it started, so a
    /// Provider that ignores being asked to stop never outlives the Server.
    pub provider_stop_timeout: Duration,
    /// How long a Session whose Provider runs a process of its own for each
    /// Session — Claude's and Codex's — may wait idle, with nothing owed on
    /// it, before that process is stopped, so idle Sessions hold no processes
    /// or pipes however many there are. Its conversation resumes from its
    /// stored Resume State at its next Turn.
    pub provider_idle_shutdown: Duration,
    /// How long before a Session's Prompt Cache lapses a scheduled Compaction
    /// of it falls due (ADR 0073). Fixed in production at two minutes.
    pub scheduled_compaction_lead: Duration,
    /// The least of a Prompt Cache's life that must be left for a scheduled
    /// Compaction to begin; a wake that comes later skips it. Fixed in
    /// production at twenty seconds.
    pub scheduled_compaction_margin: Duration,
    /// How long before a scheduled Compaction falls due a Session no Provider
    /// actor runs for is read back in for it (ADR 0102). Fixed in production
    /// at a minute.
    pub scheduled_compaction_wake_ahead: Duration,
    /// How long a pending Move waits for the Continuation a Subagent settling
    /// past its Turn leaves owed, before giving it up.
    pub move_continuation_grace: Duration,
    /// How long a newly issued Invite remains redeemable.
    pub invite_ttl: Duration,
    /// How long removing a Remote waits for that Remote to acknowledge the
    /// withdrawal before forgetting it locally regardless.
    pub remote_withdrawal_timeout: Duration,
    /// How long a Sidekick's read of a Remote waits for that Remote to answer
    /// before naming it as not answering.
    pub remote_reach_timeout: Duration,
    /// How long a Remote is given to answer a Sidekick's act that makes a new
    /// Managed Worktree there — preparing one for a Session, or Moving a
    /// Session into one — in place of the reach timeout: long enough for the
    /// Remote to wait out the Errand naming the Worktree and then make it.
    pub remote_worktree_timeout: Duration,
    /// The longest a Session's beginning waits on what the issues it is
    /// begun from say, past which it begins without (ADR-0110).
    pub issue_read_budget: Duration,
    /// The most bytes a Sidekick's read of a Remote takes of one answer before
    /// refusing what the Remote said rather than reading on.
    pub remote_reach_budget: usize,
    /// How long a Remote kept in view for what a Sidekick is owed waits, once it
    /// does not answer, before it is tried again.
    pub remote_retry_interval: Duration,
    /// How long a Remote kept in view for what a Sidekick is owed may say nothing
    /// at all — not even the keep-alive its stream sends every
    /// `sse_keepalive_interval` of its own — before it is held as not
    /// answering.
    pub remote_silence_limit: Duration,
    /// How much keeping Remotes in view for what Sidekicks are owed takes on.
    pub remote_follow_limits: RemoteFollowLimits,
    /// How many requests may await one Remote's answer at once — carried to
    /// it, probing it, or waiting their turn on its connection — past
    /// which another is refused at once rather than waiting.
    pub remote_requests_at_once: usize,
    /// How long one connection of a Pairing may take to finish its TLS
    /// handshake before it is dropped — one to the Serving listener, or one
    /// this Server opens to a Remote, through a Relay among them — so a
    /// dialer, a Serving Server or a Relay that never does holds nothing up.
    pub serving_handshake_timeout: Duration,
    /// How long, on each new dial of a Remote, its direct ways are tried
    /// alone before its Relay ways are started beside them, where no direct
    /// way has answered by then and not every one has failed: short enough
    /// that falling back costs no noticeable wait, and long enough for a
    /// direct way on the same network to answer first.
    pub direct_head_start: Duration,
    /// How long, at least, a Remote whose requests ride a joined stream goes
    /// between tries of its direct ways in the background, so a direct way
    /// that answers again is found without anything waiting on it, and one
    /// that never answers is not dialled for every request.
    pub direct_retry_interval: Duration,
    /// How often, at most, the trees of a Remote a Sidekick is owed Reports
    /// of are read again, however much the Remote says moved in them.
    pub remote_report_read_interval: Duration,
    /// How often a tree of a Remote a Sidekick is owed Reports of is read
    /// again where no stream of its own is followed for it.
    pub remote_report_poll_interval: Duration,
    /// How long after a Remote's Watches are first found ended, having woken
    /// no one, a Sidekick told they ran is told they ended: the Continuation
    /// a Watch's settling wakes begins only once its Agent writes, some time
    /// after the Watch is gone.
    pub remote_report_wake_grace: Duration,
    /// How often, at most, a Server stores what its Remotes have told it of
    /// the Relays they Serve through, however often they tell it: each
    /// change is kept up with at once, and stored once this has passed, or
    /// as the Server stops.
    pub told_relays_store_interval: Duration,
    /// How long a token issued for an offer to pair back lives: long enough
    /// for the machine it is bound to to redeem it, since it is issued only as
    /// it is about to be spent, and retired however that ends.
    pub pair_back_invite_ttl: Duration,
    /// How soon, at the least, an accepted offer whose last try came to
    /// nothing is tried again, on either side, while the two are connected.
    pub pair_back_retry_interval: Duration,
    /// Whether a listener bound to a loopback address counts as a way to offer
    /// another machine. It never does, but for tests whose Servers are all on
    /// one machine.
    pub pair_back_offers_loopback: bool,
    /// Whether direct ways pointing to loopback (`127.0.0.0/8`, `::1`) are
    /// accepted in manual invites, stored records, and dialling. Always `false`
    /// in production; enabled only by single-machine test harnesses.
    pub allow_loopback_direct_ways: bool,
    /// Exercise byte joins and their stream-specific failure modes without
    /// racing a packet dial, even against a packet-capable relay.
    pub byte_only_dialer_for_tests: bool,
    /// Periodic refresh interval for enumerating direct addresses while a
    /// wildcard Serving TCP listener is open (defaults to 5 seconds).
    pub direct_address_refresh_interval: Duration,
    /// Injectable OS interface scanner for the Serving TCP listener's live
    /// direct addresses (`None` uses the production `if_addrs` scanner).
    pub direct_address_scanner: Option<SharedInterfaceScanner>,
    /// Whether live desktop LAN discovery (per-interface mDNS advertiser +
    /// independent browser) starts with the Server (defaults to `true`).
    pub enable_lan_discovery: bool,
    /// The protocol the Server speaks across its Pairings, as a Peer and as
    /// a Serving Server: its version and its floor, injectable so a test can
    /// stand a Server at any release.
    pub pairing_protocol: PairingProtocol,
    /// Which proxy, if any, each direct way of a Remote is dialled through:
    /// those the environment names, unless a test gives its own.
    pub direct_proxies: DirectProxies,
    /// Injectable Hyper-V / vsock transport seam (`None` uses the platform
    /// transport: `AF_HYPERV` on Windows, `AF_VSOCK` on WSL2 Linux,
    /// unsupported elsewhere).
    pub wsl_transport: Option<SharedWslTransport>,
    /// Injectable Windows `wsl.exe` / Job Object host seam (`None` uses the
    /// platform host: `WindowsWslHost` on Windows, `UnsupportedWslHost`
    /// elsewhere). Builder-injected in tests only — never read from env vars.
    pub wsl_host: Option<SharedWslHost>,
    /// Builder-configurable intervals for the Windows WSL2 supervisor and
    /// zero-wake `VmId` watcher.
    pub wsl_supervisor: crate::wsl::WslSupervisorTimings,
    /// Optional override for `SHAMAN_WSL_BINARY` (builder-injected for parallel
    /// tests so they do not mutate process-global environment variables).
    pub wsl_env_binary: Option<String>,
    /// Test-only override for Windows Server identity keeping & release-build
    /// policy (e.g. simulating a TPM-less Windows release host for ADR-0096
    /// separate consent tests).
    #[doc(hidden)]
    pub identity_test_override: Option<TestIdentityOverride>,
    /// Staged post-quantum interactive pairing hook binding a live
    /// `PqServingCore` and carried-stream dialler to this Server's immediate
    /// `interactive_pairing` setting watch channel.
    #[doc(hidden)]
    pub interactive_pairing_hook: Option<InteractivePairingHookHandle>,
    /// How long each call to the platform credential store, or to the
    /// hardware, the Server's identity key is kept in may take before it
    /// counts as unavailable.
    pub identity_store_timeout: Duration,
    /// How long a signature by a hardware-backed identity key may take,
    /// waiting its turn included, before it is given up on: well inside
    /// `serving_handshake_timeout`, as a TLS handshake waits on it.
    pub identity_sign_timeout: Duration,
    /// How long the Remotes and Relays are given, all at once, to hear this
    /// Server forget them under its old identity key as it replaces it.
    pub identity_forget_budget: Duration,
    /// How long a Relay may take to answer each thing this Server asks of it
    /// — connecting and proving its key, beginning a login, forgetting its
    /// Login — before the Server stops waiting.
    pub relay_answer_timeout: Duration,
    /// How long the Server first waits before trying again to reach a Relay
    /// it has logged in at, doubling each time it still does not answer, up
    /// to `relay_retry_max`.
    pub relay_retry_initial: Duration,
    pub relay_retry_max: Duration,
    /// How often the Server asks a Relay it is connected to whether it still
    /// answers.
    pub relay_heartbeat_interval: Duration,
    /// How long that Relay may take to answer before the Server holds it as
    /// having stopped answering, reads it Unreachable, and connects again.
    pub relay_heartbeat_timeout: Duration,
    /// How long a Pairing's connection — dialled to a direct way, or joined
    /// at a Relay — may carry nothing in before either Server asks, inside
    /// its pinned-key TLS, whether the other still answers.
    pub pairing_keepalive_interval: Duration,
    /// How long the other Server may take to answer before the connection is
    /// given up. Only the answer counts, not whatever else comes meanwhile,
    /// so a healthy connection is given up too where the ask or the answer
    /// waits behind more than this much of what is already on its way: up to
    /// the little over 25 MiB its windows let either side send ahead, which
    /// the default 30 s carries over a link of about 7 Mbit/s and no slower.
    pub pairing_keepalive_timeout: Duration,
    /// How long a starting server waits for the channel's election lock to
    /// come free before conceding that another server owns the channel. See
    /// `ElectionLock::take` for why a stopped server's lock can outlive it.
    pub election_handoff: Duration,
    /// How often a running Server looks to see that it still stands for its
    /// Channel — that its state directory, and the election lock in it, were
    /// not removed from under it, and that no other instance is published in
    /// its place — and stops once it does not. See `election` for what counts.
    pub state_dir_check_interval: Duration,
    /// How often a running Server reads its Config Documents again, to follow
    /// what they come to say by any hand but its own.
    pub config_document_check_interval: Duration,
    /// How long one of the seconds a Broker wait's `timeout_seconds` counts
    /// lasts, so a test observes a wait's bounds without waiting them out.
    pub broker_wait_second: Duration,
    /// Length of a second for inactivity notices.
    pub subagent_inactivity_second: Duration,
    /// How often a Broker wait still waiting reports progress, keeping the
    /// idle window of the harness that called it open (ADR 0034).
    pub broker_wait_progress_interval: Duration,
    /// How long a Broker call waits for its Provider to say which of the Agents
    /// on its connection made it.
    pub broker_call_placed_within: Duration,
    /// How long a Sidekick's Clone of a Repository URL may run before it is
    /// stopped and refused, leaving nothing behind: well within the fifteen
    /// minutes every Provider allows a Broker call, so a Repository too big
    /// to Clone in time is refused in words rather than cut off unanswered.
    pub workspace_clone_timeout: Duration,
    /// How long a stopping Server waits, among what it lets go of
    /// gracefully, for what Clones have left to see through on their own —
    /// naming a whole clone, removing one — before it lets go of them too;
    /// what is left then is removed at the next start.
    pub workspace_clone_settle: Duration,
    /// How long after it was last uploaded or bound by an admitted Prompt an
    /// Attachment is left in place even once no Session references it, since
    /// a Prompt still in admission may be about to bind it (ADR 0037).
    pub attachment_grace: Duration,
    /// How long a Server that has had no Session work to flush waits between
    /// sweeps of orphaned Attachments, since an upload alone never wakes the
    /// storage writer.
    pub attachment_sweep_interval: Duration,
    /// How long one Agent Message's files are given together, as the
    /// Message stops being written, to be read as its Pictures (ADR-0086),
    /// and one Tool Call's, as it settles, to be read as the Pictures it
    /// returned (ADR-0088). A picture not read by then could not be read.
    pub picture_file_reading: Duration,
    /// How long the storage writer, holding a Session storage refused to
    /// save, waits before an idle tick tries it again.
    pub save_retry_interval: Duration,
    /// How long a Session tree goes unused, with nothing holding it, before
    /// its histories are evicted from memory, to be read back from storage
    /// at their next access.
    pub session_idle_eviction: Duration,
    /// How often the store looks for Session trees gone unused that long.
    pub session_eviction_interval: Duration,
    /// How long after a remote brokered Subagent whose Peer's Pairing ended
    /// could not be deleted the Server tries again (ADR-0095).
    pub orphaned_subagent_retry: Duration,
    /// How long after a Peer is first seen since that was last stored it is
    /// stored again when each Peer was: so however much they ask, at most
    /// once in this long.
    pub peer_last_seen_flush_interval: Duration,
    /// How many times a spawn of, or a Delegation to, a brokered Subagent on
    /// a Remote whose answer was lost is asked, the first among them, and
    /// how long apart (ADR-0095).
    pub remote_subagent_attempts: u32,
    pub remote_subagent_attempt_interval: Duration,
    /// The most a followed remote brokered Subagent's Remote that does not
    /// answer is waited on before it is tried again, the wait doubling from
    /// `remote_retry_interval` up to it (ADR-0095).
    pub remote_subagent_retry_max: Duration,
    /// Where the Server reads the time an Attachment's grace and the sweep
    /// interval are measured by, and the moment a Sidekick's listing of
    /// Sessions reads auto-settle against.
    pub clock: ServerClock,
    /// Where the ACP Registry is read from and how long its reads and
    /// downloads may take; injectable so a test stands a fixture server in
    /// for it at millisecond scale.
    pub acp_registry: crate::provider::AcpRegistryAccess,
    /// Where the Forge Hosts are reached, which `gh` is run, the environment
    /// credentials are read from, and how long each wait lasts; injectable so
    /// a test stands a fake GitHub and a fake `gh` in at millisecond scale
    /// (ADR-0109).
    pub forge: crate::forge::ForgeAccess,
    /// How long which pull request a branch has is believed before it is
    /// read of its Forge again, and how long a Worktree counts as one someone
    /// is looking at.
    pub branch_statuses: crate::forge::BranchStatusTimings,
    /// How often the pull requests Sessions watch are looked at, and how soon
    /// an Agent that could not be woken to hear of one is tried again
    /// (ADR-0111).
    pub pull_request_watches: crate::forge::PullRequestWatchTimings,
    /// The longest a commit or a push of a stacked git action may take, the
    /// user's own hooks among it, before it is stopped.
    pub git_hook_timeout: Duration,
    /// How long a commit or a push to be stopped, its hooks and all they
    /// started are given to end once asked to, before they are ended.
    pub git_hook_grace: Duration,
    /// How long a Session begun on a pull request waits for what it is told
    /// of it to be read afresh, before it begins on what its link says.
    pub pull_request_read_budget: Duration,
    /// Where updates come from, if anywhere, what is installed, and how often
    /// the updater checks; injectable so a test stands a release server in
    /// for GitHub's, poses its install, and checks at millisecond scale.
    pub updates: crate::updater::UpdaterAccess,
    /// The build the Server says it is, where a test stands it in for another build, as one an update moves to; the
    /// build of its own executable where none is given.
    pub build_identity: Option<String>,
    /// Injectable headless browser runner for `preview_visual` (`None` uses the
    /// real sandboxed Chrome Headless Shell managed beneath `data_dir`).
    pub visual_preview_runner: Option<SharedVisualPreviewRunner>,
    /// Injectable bundled visual library catalog (`None` uses the verified
    /// catalog compiled into this server).
    pub visual_libraries: Option<crate::visual_preview::BundledLibraryCatalog>,
    /// Injectable managed preview browser manager for exercising controlled
    /// downloads, verification, coalescing, and policy transitions without
    /// fetching from the public internet.
    pub preview_browser: Option<SharedPreviewBrowserManager>,
    /// Injectable low-data / metered connection probe for automatic preview
    /// browser installation (`None` uses [`crate::preview_browser::SystemNetworkPolicyProbe`]).
    pub preview_network_policy: Option<SharedNetworkPolicyProbe>,
    /// Heartbeat interval for MCP progress notifications during preview browser
    /// installation so provider harnesses keep the call pending without polling.
    pub visual_preview_progress_interval: Duration,
    /// Execution timeout, concurrency cap, and expiry TTL for `preview_visual`.
    pub visual_preview: crate::visual_preview::VisualPreviewConfig,
}

impl Default for ServerTimings {
    fn default() -> Self {
        // What a Server's redeeming side is given, and what its Serving side
        // shares of it, are the redeemer's own defaults.
        let redeemer = crate::pairing::RedeemerTimings::default();
        Self {
            sse_keepalive_interval: Duration::from_secs(10),
            local_connectivity_heartbeat_interval:
                crate::protocol::DEFAULT_LOCAL_STREAM_HEARTBEAT_INTERVAL,
            remote_topology_heartbeat_interval:
                crate::protocol::DEFAULT_REMOTE_TOPOLOGY_HEARTBEAT_INTERVAL,
            remote_topology_latency_refresh_interval:
                crate::protocol::DEFAULT_REMOTE_LATENCY_REFRESH_INTERVAL,
            remote_topology_history_ttl: crate::protocol::CONNECTIVITY_HISTORY_TTL,
            remote_topology_stale_after: crate::protocol::DEFAULT_REMOTE_TOPOLOGY_STALE_AFTER,
            remote_topology_expire_after: crate::protocol::DEFAULT_REMOTE_TOPOLOGY_EXPIRE_AFTER,
            remote_topology_stagger_step: crate::protocol::DEFAULT_REMOTE_TOPOLOGY_STAGGER_STEP,
            remote_topology_max_stagger_delay:
                crate::protocol::DEFAULT_REMOTE_TOPOLOGY_MAX_STAGGER_DELAY,
            remote_topology_reporter_bytes_per_sec:
                crate::protocol::DEFAULT_REPORTER_BUDGET_BYTES_PER_SEC,
            remote_topology_reporter_burst_bytes: crate::protocol::DEFAULT_REPORTER_BURST_BYTES,
            remote_topology_viewer_bytes_per_sec:
                crate::protocol::DEFAULT_VIEWER_BUDGET_BYTES_PER_SEC,
            remote_topology_viewer_burst_bytes: crate::protocol::DEFAULT_VIEWER_BURST_BYTES,
            tailscale_refresh_interval: crate::protocol::DEFAULT_TAILSCALE_REFRESH_INTERVAL,
            tailscale_sample_ttl: crate::protocol::DEFAULT_TAILSCALE_SAMPLE_TTL,
            tailscale_provider: None,
            tailscale_route_inspector: None,
            tailscale_wake_poll_interval: Duration::from_secs(2),
            tailscale_wake_clock: None,
            remote_topology_detail_ref_ttl: crate::protocol::DEFAULT_REMOTE_TOPOLOGY_DETAIL_REF_TTL,
            checkout_observation_interval: Duration::from_secs(1),
            root_discovery_memo: Duration::from_secs(3),
            root_discovery_wait: Duration::from_secs(1),
            reference_lookup_timeout: Duration::from_secs(2),
            provider_detection_timeout: Duration::from_secs(10),
            worktree_reclaim_startup_delay: Duration::from_secs(1),
            worktree_reclaim_interval: Duration::from_secs(60 * 60),
            worktree_reclaim_day: Duration::from_secs(24 * 60 * 60),
            worktree_reclaim_registry_read_timeout: Duration::from_secs(30),
            checkout_skill_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_millis(100),
            peer_request_arrival_grace: Duration::from_millis(500),
            shutdown_deadline: SHUTDOWN_DEADLINE,
            shutdown_overrun: SHUTDOWN_OVERRUN,
            shutdown_cutoff_margin: CUTOFF_MARGIN,
            errand_timeout: DEFAULT_ERRAND_TIMEOUT,
            worktree_naming_timeout: DEFAULT_WORKTREE_NAMING_TIMEOUT,
            provider_stop_timeout: crate::provider::PROVIDER_STOP_TIMEOUT,
            provider_idle_shutdown: crate::provider::PROVIDER_IDLE_SHUTDOWN,
            scheduled_compaction_lead: crate::provider::SCHEDULED_COMPACTION_LEAD,
            scheduled_compaction_margin: crate::provider::SCHEDULED_COMPACTION_MARGIN,
            scheduled_compaction_wake_ahead: crate::provider::SCHEDULED_COMPACTION_WAKE_AHEAD,
            move_continuation_grace: crate::provider::MOVE_CONTINUATION_GRACE,
            invite_ttl: Duration::from_secs(10 * 60),
            remote_withdrawal_timeout: redeemer.withdrawal_timeout,
            remote_reach_timeout: Duration::from_secs(10),
            remote_worktree_timeout: Duration::from_secs(20),
            issue_read_budget: Duration::from_secs(8),
            remote_reach_budget: 64 * 1024 * 1024,
            remote_retry_interval: Duration::from_secs(5),
            remote_silence_limit: Duration::from_secs(30),
            remote_follow_limits: RemoteFollowLimits::default(),
            remote_requests_at_once: crate::pairing::AWAITED_AT_ONCE,
            invite_review_ttl: redeemer.invite_review_ttl,
            serving_handshake_timeout: redeemer.handshake_timeout,
            direct_head_start: redeemer.direct_head_start,
            direct_retry_interval: redeemer.direct_retry_interval,
            remote_report_read_interval: Duration::from_millis(250),
            remote_report_poll_interval: Duration::from_secs(5),
            remote_report_wake_grace: Duration::from_secs(60),
            told_relays_store_interval: redeemer.told_relays_store_interval,
            pair_back_invite_ttl: Duration::from_secs(2 * 60),
            pair_back_retry_interval: Duration::from_secs(60),
            pair_back_offers_loopback: false,
            allow_loopback_direct_ways: false,
            byte_only_dialer_for_tests: false,
            direct_address_refresh_interval:
                crate::serving::DEFAULT_DIRECT_ADDRESS_REFRESH_INTERVAL,
            direct_address_scanner: None,
            enable_lan_discovery: true,
            pairing_protocol: PairingProtocol::CURRENT,
            direct_proxies: DirectProxies::from_environment(),
            identity_store_timeout: crate::serving::IDENTITY_STORE_TIMEOUT,
            identity_sign_timeout: crate::serving::IDENTITY_SIGN_TIMEOUT,
            identity_forget_budget: crate::identity_admin::FORGET_BUDGET,
            relay_answer_timeout: Duration::from_secs(10),
            relay_retry_initial: Duration::from_secs(1),
            relay_retry_max: Duration::from_secs(60),
            relay_heartbeat_interval: Duration::from_secs(30),
            relay_heartbeat_timeout: Duration::from_secs(10),
            pairing_keepalive_interval: redeemer.keepalive.interval,
            pairing_keepalive_timeout: redeemer.keepalive.timeout,
            election_handoff: Duration::from_secs(1),
            state_dir_check_interval: STATE_DIR_CHECK_INTERVAL,
            config_document_check_interval: Duration::from_secs(1),
            broker_wait_second: broker::WaitTimings::default().second,
            subagent_inactivity_second: Duration::from_secs(1),
            broker_wait_progress_interval: broker::WaitTimings::default().progress_every,
            broker_call_placed_within: broker::CALL_PLACED_WITHIN,
            workspace_clone_timeout: Duration::from_secs(10 * 60),
            workspace_clone_settle: Duration::from_secs(3),
            attachment_grace: crate::attachments::ATTACHMENT_GRACE,
            attachment_sweep_interval: crate::attachments::ATTACHMENT_SWEEP_INTERVAL,
            picture_file_reading: crate::pictures::PICTURE_FILE_READING,
            save_retry_interval: crate::storage::SAVE_RETRY_INTERVAL,
            session_idle_eviction: crate::sessions::SESSION_IDLE_EVICTION,
            session_eviction_interval: crate::sessions::SESSION_EVICTION_INTERVAL,
            orphaned_subagent_retry: Duration::from_secs(30),
            peer_last_seen_flush_interval: Duration::from_secs(5 * 60),
            remote_subagent_attempts: 3,
            remote_subagent_attempt_interval: Duration::from_millis(500),
            remote_subagent_retry_max: Duration::from_secs(60),
            clock: ServerClock::default(),
            acp_registry: crate::provider::AcpRegistryAccess::default(),
            forge: crate::forge::ForgeAccess::default(),
            branch_statuses: crate::forge::BranchStatusTimings::default(),
            pull_request_watches: crate::forge::PullRequestWatchTimings::default(),
            git_hook_timeout: Duration::from_secs(5 * 60),
            git_hook_grace: Duration::from_secs(2),
            pull_request_read_budget: Duration::from_secs(5),
            updates: crate::updater::UpdaterAccess::default(),
            build_identity: None,
            wsl_transport: None,
            wsl_host: None,
            wsl_supervisor: crate::wsl::WslSupervisorTimings::default(),
            wsl_env_binary: None,
            identity_test_override: None,
            interactive_pairing_hook: None,
            visual_preview_runner: None,
            visual_libraries: None,
            preview_browser: None,
            preview_network_policy: None,
            visual_preview_progress_interval:
                crate::visual_preview::DEFAULT_PREVIEW_PROGRESS_INTERVAL,
            visual_preview: crate::visual_preview::VisualPreviewConfig::default(),
        }
    }
}

pub use crate::serving::{
    DEFAULT_DIRECT_ADDRESS_REFRESH_INTERVAL, InterfaceAddress, InterfaceScanner,
};

/// Wrapper around `Arc<dyn InterfaceScanner>` implementing `Debug` so
/// [`ServerTimings`] retains `#[derive(Clone, Debug)]`.
#[derive(Clone)]
pub struct SharedInterfaceScanner(pub Arc<dyn crate::serving::InterfaceScanner>);

impl std::fmt::Debug for SharedInterfaceScanner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedInterfaceScanner")
            .finish_non_exhaustive()
    }
}

/// Wrapper around `Arc<dyn WslTransport>` implementing `Debug` so
/// [`ServerTimings`] retains `#[derive(Clone, Debug)]`.
#[derive(Clone)]
pub struct SharedWslTransport(pub Arc<dyn crate::pairing::WslTransport>);

impl std::fmt::Debug for SharedWslTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedWslTransport")
            .field("can_dial", &self.0.can_dial())
            .finish()
    }
}

/// Wrapper around `Arc<dyn WslHost>` implementing `Debug` so
/// [`ServerTimings`] retains `#[derive(Clone, Debug)]`.
#[derive(Clone)]
pub struct SharedWslHost(pub Arc<dyn crate::wsl::WslHost>);

impl std::fmt::Debug for SharedWslHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedWslHost")
            .field("is_supported", &self.0.is_supported())
            .finish()
    }
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct InteractivePairingHookHandle(
    pub(crate) crate::serving::pq_interactive::InteractivePairingHook,
);

#[doc(hidden)]
#[derive(Clone)]
pub struct TestIdentityOverride {
    pub(crate) keeping: crate::serving::IdentityKeeping,
    pub(crate) release_build: bool,
}

impl std::fmt::Debug for TestIdentityOverride {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestIdentityOverride")
            .field("release_build", &self.release_build)
            .finish()
    }
}

impl ServerTimings {
    pub fn with_remote_withdrawal_timeout(mut self, timeout: Duration) -> Self {
        self.remote_withdrawal_timeout = timeout;
        self
    }

    /// Injects a custom [`crate::pairing::WslTransport`] into both the
    /// Server's redeeming side (`WayDialer`) and Serving side (`ActiveServing`).
    pub fn with_wsl_transport(mut self, transport: Arc<dyn crate::pairing::WslTransport>) -> Self {
        self.wsl_transport = Some(SharedWslTransport(transport));
        self
    }

    /// Injects a custom [`crate::wsl::WslHost`] into the Server's WSL2
    /// supervisor (builder-injected for tests only).
    pub fn with_wsl_host(mut self, host: Arc<dyn crate::wsl::WslHost>) -> Self {
        self.wsl_host = Some(SharedWslHost(host));
        self
    }

    /// Configures millisecond-scale timing intervals for the WSL2 supervisor
    /// and zero-wake `VmId` watcher.
    pub fn with_wsl_supervisor_timings(
        mut self,
        timings: crate::wsl::WslSupervisorTimings,
    ) -> Self {
        self.wsl_supervisor = timings;
        self
    }

    /// Overrides `SHAMAN_WSL_BINARY` for this Server instance (used by tests to
    /// exercise dev-channel binary resolution without mutating process env).
    pub fn with_wsl_env_binary(mut self, binary: impl Into<String>) -> Self {
        self.wsl_env_binary = Some(binary.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_test_identity(
        mut self,
        keeping: crate::serving::IdentityKeeping,
        release_build: bool,
    ) -> Self {
        self.identity_test_override = Some(TestIdentityOverride {
            keeping,
            release_build,
        });
        self
    }

    /// Simulates a TPM-less release-build host with no platform credential
    /// store so integration tests can verify separate Windows-host ADR-0096
    /// identity handling without mutating process environment variables.
    #[doc(hidden)]
    pub fn with_tpm_less_release_identity_for_tests(mut self) -> Self {
        let store: Arc<dyn crate::secret_store::SecretStore> =
            Arc::new(crate::secret_store::NoSecretStore);
        self.identity_test_override = Some(TestIdentityOverride {
            keeping: crate::serving::IdentityKeeping {
                backend: Arc::new(crate::serving::SoftwareOnlyIdentityBackend::new(
                    store.clone(),
                )),
                store,
                selection: crate::serving::Selection::ReleaseBuild,
                strategy: None,
                channel: "release".to_owned(),
            },
            release_build: true,
        });
        self
    }

    /// Bounds how long a Sidekick's read of a Remote waits for it to answer;
    /// injectable so tests see a Remote that says nothing named as not
    /// answering without waiting out the default.
    pub fn with_remote_reach_timeout(mut self, timeout: Duration) -> Self {
        self.remote_reach_timeout = timeout;
        self
    }

    /// Bounds how long a Session's beginning waits on the issues it is begun
    /// from; injectable so tests see a tracker that says nothing passed over
    /// without waiting out the default.
    pub fn with_issue_read_budget(mut self, budget: Duration) -> Self {
        self.issue_read_budget = budget;
        self
    }

    /// Bounds how long a Remote is given to answer an act that makes a new
    /// Managed Worktree there; injectable so tests see one that says nothing
    /// named as not answering without waiting out the default.
    pub fn with_remote_worktree_timeout(mut self, timeout: Duration) -> Self {
        self.remote_worktree_timeout = timeout;
        self
    }

    /// Bounds how many bytes of one answer a Sidekick's read of a Remote
    /// takes; injectable so tests see an answer past it refused without
    /// sending the default's worth.
    pub fn with_remote_reach_budget(mut self, bytes: usize) -> Self {
        self.remote_reach_budget = bytes;
        self
    }

    /// Bounds how long a Remote kept in view for what a Sidekick is owed waits to
    /// be tried again once it does not answer; injectable so tests see it
    /// answer again without waiting out the default.
    pub fn with_remote_retry_interval(mut self, interval: Duration) -> Self {
        self.remote_retry_interval = interval;
        self
    }

    /// Bounds how long a Remote kept in view for what a Sidekick is owed may say
    /// nothing before it is held as not answering; injectable so tests see
    /// a silent Remote let go without waiting out the default.
    pub fn with_remote_silence_limit(mut self, limit: Duration) -> Self {
        self.remote_silence_limit = limit;
        self
    }

    /// Bounds how much keeping Remotes in view for what Sidekicks are owed takes
    /// on; injectable so tests see each bound reached without making that
    /// much.
    pub fn with_remote_follow_limits(mut self, limits: RemoteFollowLimits) -> Self {
        self.remote_follow_limits = limits;
        self
    }

    /// Bounds how many requests may await one Remote's answer at once;
    /// injectable so tests see the bound reached without holding that many
    /// open.
    pub fn with_remote_requests_at_once(mut self, requests: usize) -> Self {
        self.remote_requests_at_once = requests;
        self
    }
    /// Paces the reading of a Remote's trees a Sidekick is owed Reports of:
    /// no more often than once each `read`, and once each `poll` where no
    /// stream of its own is followed; injectable so tests see both without
    /// waiting out the defaults.
    pub fn with_remote_report_reads(mut self, read: Duration, poll: Duration) -> Self {
        self.remote_report_read_interval = read;
        self.remote_report_poll_interval = poll;
        self
    }

    /// Bounds how long a Remote's Watches found ended are waited on for the
    /// Continuation they may have woken before a Sidekick is told they woke
    /// no one; injectable so tests see it told without waiting out the
    /// default.
    pub fn with_remote_report_wake_grace(mut self, grace: Duration) -> Self {
        self.remote_report_wake_grace = grace;
        self
    }

    /// Bounds how long a connection of a Pairing may take to finish its TLS
    /// handshake; injectable so tests see a silent dialer dropped without
    /// waiting out the default.
    pub fn with_serving_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.serving_handshake_timeout = timeout;
        self
    }

    /// Bounds how long a token issued for an offer to pair back lives, and so
    /// how long a redemption of one is waited on; injectable so tests see one
    /// given up without waiting out the default.
    pub fn with_pair_back_invite_ttl(mut self, ttl: Duration) -> Self {
        self.pair_back_invite_ttl = ttl;
        self
    }

    /// Has a listener bound to a loopback address count as a way to offer, for
    /// tests whose Servers are all on one machine.
    pub fn with_pair_back_offering_loopback(mut self) -> Self {
        self.pair_back_offers_loopback = true;
        self.allow_loopback_direct_ways = true;
        self
    }

    /// Permits loopback direct ways (`127.0.0.0/8`, `::1`) in manual invites,
    /// stored records, and dialling for single-machine integration test
    /// harnesses without offering loopback automatically from the listener.
    pub fn with_loopback_direct_ways(mut self) -> Self {
        self.allow_loopback_direct_ways = true;
        self
    }

    /// Injects the periodic refresh interval used while a wildcard Serving TCP
    /// listener is open (defaults to 5 seconds).
    pub fn with_direct_address_refresh_interval(mut self, interval: Duration) -> Self {
        self.direct_address_refresh_interval = interval;
        self
    }

    /// Injects the interface scanner used by the Serving TCP listener's live
    /// direct-address source.
    pub fn with_direct_address_scanner(
        mut self,
        scanner: Arc<dyn crate::serving::InterfaceScanner>,
    ) -> Self {
        self.direct_address_scanner = Some(SharedInterfaceScanner(scanner));
        self
    }

    /// Sets how soon an accepted offer whose last try came to nothing is tried
    /// again; injectable so tests see it tried again without waiting out the
    /// default.
    pub fn with_pair_back_retry_interval(mut self, interval: Duration) -> Self {
        self.pair_back_retry_interval = interval;
        self
    }

    /// Bounds how long a stopping Provider Session, and then each Provider
    /// runtime as the Server stops, is waited on; injectable so tests see a
    /// Provider that ignores being asked to stop taken down without waiting
    /// out the default.
    pub fn with_provider_stop_timeout(mut self, timeout: Duration) -> Self {
        self.provider_stop_timeout = timeout;
        self
    }

    /// Bounds how long a pending Move waits on an owed Continuation; injectable
    /// so tests see it given up without waiting out the default.
    pub fn with_move_continuation_grace(mut self, grace: Duration) -> Self {
        self.move_continuation_grace = grace;
        self
    }

    /// Bounds how long an idle Session keeps a Provider process of its own;
    /// injectable so tests see it stopped, and the conversation resumed,
    /// without waiting out the default.
    pub fn with_provider_idle_shutdown(mut self, idle: Duration) -> Self {
        self.provider_idle_shutdown = idle;
        self
    }

    /// Sets how long before a Prompt Cache lapses a scheduled Compaction
    /// falls due; injectable so tests choose a lead apart from the lifetimes
    /// they inject.
    pub fn with_scheduled_compaction_lead(mut self, lead: Duration) -> Self {
        self.scheduled_compaction_lead = lead;
        self
    }

    /// Sets the least of a Prompt Cache's life that must be left for a
    /// scheduled Compaction to begin; injectable so tests choose it apart
    /// from the lead.
    pub fn with_scheduled_compaction_margin(mut self, margin: Duration) -> Self {
        self.scheduled_compaction_margin = margin;
        self
    }

    /// Sets how long before a scheduled Compaction falls due a Session no
    /// Provider actor runs for is read back in for it; injectable so tests
    /// choose it against the eviction they inject.
    pub fn with_scheduled_compaction_wake_ahead(mut self, ahead: Duration) -> Self {
        self.scheduled_compaction_wake_ahead = ahead;
        self
    }

    /// Bounds how long a Server's stop may take, gracefully and then over
    /// the steps it never skips; injectable so tests see a stop that would
    /// never finish cut short without waiting out the defaults.
    pub fn with_shutdown_deadline(mut self, deadline: Duration, overrun: Duration) -> Self {
        self.shutdown_deadline = deadline;
        self.shutdown_overrun = overrun;
        self
    }

    /// Sets how long past a stop's deadline and overrun, or past its Server
    /// stopping, a Server process may run before its cutoff ends it;
    /// injectable so tests see a process cut off without waiting out the
    /// default.
    pub fn with_shutdown_cutoff_margin(mut self, margin: Duration) -> Self {
        self.shutdown_cutoff_margin = margin;
        self
    }

    /// Sets how long each new dial of a Remote tries its direct ways alone
    /// before starting its Relay ways; injectable so tests see the Relay
    /// take over without waiting out the default, or hold it back.
    pub fn with_direct_head_start(mut self, head_start: Duration) -> Self {
        self.direct_head_start = head_start;
        self
    }

    /// Sets how often, at most, the Server stores what its Remotes told it
    /// of the Relays they Serve through; injectable so tests see it stored
    /// without waiting out the default.
    pub fn with_told_relays_store_interval(mut self, interval: Duration) -> Self {
        self.told_relays_store_interval = interval;
        self
    }

    /// Sets how long, at least, a Remote whose requests ride a joined stream
    /// goes between tries of its direct ways in the background; injectable
    /// so tests see the direct way found again, and the tries paced, without
    /// waiting out the default.
    pub fn with_direct_retry_interval(mut self, interval: Duration) -> Self {
        self.direct_retry_interval = interval;
        self
    }

    /// Reaches the Forge Hosts, and runs `gh`, as `access` says.
    pub fn with_forge(mut self, access: crate::forge::ForgeAccess) -> Self {
        self.forge = access;
        self
    }

    /// Reads the ACP Registry, and downloads from it, as `access` says.
    pub fn with_acp_registry(mut self, access: crate::provider::AcpRegistryAccess) -> Self {
        self.acp_registry = access;
        self
    }

    pub fn with_direct_proxies(mut self, proxies: DirectProxies) -> Self {
        self.direct_proxies = proxies;
        self
    }

    /// Bounds how long a Relay may take to answer each thing asked of it;
    /// injectable so tests see a Relay that says nothing given up on without
    /// waiting out the default.
    pub fn with_relay_answer_timeout(mut self, timeout: Duration) -> Self {
        self.relay_answer_timeout = timeout;
        self
    }

    /// Paces how the Server tries again to reach a Relay it has logged in at:
    /// after `initial` at first, doubling up to `max`; injectable so tests see
    /// a Relay recover without waiting out the defaults.
    pub fn with_relay_retry_backoff(mut self, initial: Duration, max: Duration) -> Self {
        self.relay_retry_initial = initial;
        self.relay_retry_max = max;
        self
    }

    /// Paces how the Server makes sure a Relay it is connected to still
    /// answers: asking every `interval`, and giving it `timeout` to; injectable
    /// so tests see a Relay that falls silent held Unreachable without
    /// waiting out the defaults.
    pub fn with_relay_heartbeat(mut self, interval: Duration, timeout: Duration) -> Self {
        self.relay_heartbeat_interval = interval;
        self.relay_heartbeat_timeout = timeout;
        self
    }

    /// Paces how each Server on a Pairing's connection makes sure the other
    /// still answers: asking once it has carried nothing in for `interval`,
    /// and giving the other `timeout` to answer; injectable so tests see a
    /// silent Server given up on without waiting out the defaults.
    pub fn with_pairing_keepalive(mut self, interval: Duration, timeout: Duration) -> Self {
        self.pairing_keepalive_interval = interval;
        self.pairing_keepalive_timeout = timeout;
        self
    }

    pub fn with_checkout_skill_timeout(mut self, timeout: Duration) -> Self {
        self.checkout_skill_timeout = timeout;
        self
    }
    pub fn with_checkout_observation_interval(mut self, interval: Duration) -> Self {
        self.checkout_observation_interval = interval;
        self
    }
    /// Bounds how long a Workspace listing reuses the last discovery of the
    /// Workspace Roots; injectable so a test sees a Repository made since
    /// listed at once, or a scan reused, without waiting out the default.
    pub fn with_root_discovery_memo(mut self, memo: Duration) -> Self {
        self.root_discovery_memo = memo;
        self
    }
    /// Bounds how long anything waits on a discovery of the Workspace Roots,
    /// or on reading where each Workspace Registry entry is presented, and
    /// how long such a reading goes unanswered before its entry is listed as
    /// unavailable; injectable so a test sees what a scan found once it is
    /// caught up however slowly it runs, or sees a stalled scan or reading
    /// waited on only briefly.
    pub fn with_root_discovery_wait(mut self, wait: Duration) -> Self {
        self.root_discovery_wait = wait;
        self
    }
    pub fn with_worktree_reclaim_startup_delay(mut self, delay: Duration) -> Self {
        self.worktree_reclaim_startup_delay = delay;
        self
    }
    /// Holds the scheduled Worktree Reclaim off for longer than any test
    /// runs, so a Server in a test's process never reclaims a Worktree on
    /// its own schedule. It knows none of the Sessions working in the
    /// Worktrees of a Repository it comes to know, and would take every
    /// clean one Shaman made there for an orphan: a test that is not about
    /// Reclaim holds it off, in case its Server comes to know a Repository
    /// of the developer's own. A Session deleted or Moved still has its own
    /// Repository's orphans checked at once.
    pub fn without_scheduled_worktree_reclaim(self) -> Self {
        self.with_worktree_reclaim_startup_delay(Duration::from_secs(365 * 24 * 60 * 60))
    }
    pub fn with_worktree_reclaim_interval(mut self, interval: Duration) -> Self {
        self.worktree_reclaim_interval = interval;
        self
    }
    pub fn with_worktree_reclaim_day(mut self, day: Duration) -> Self {
        self.worktree_reclaim_day = day;
        self
    }
    pub fn with_worktree_reclaim_registry_read_timeout(mut self, timeout: Duration) -> Self {
        self.worktree_reclaim_registry_read_timeout = timeout;
        self
    }

    /// Sets how often a running Server reads its Config Documents again;
    /// injectable so tests see one change without waiting out the default.
    pub fn with_config_document_check_interval(mut self, interval: Duration) -> Self {
        self.config_document_check_interval = interval;
        self
    }

    /// Sets how often a running Server looks to see that it still stands for
    /// its Channel; injectable so tests see a Server whose state directory is
    /// removed stop without waiting out the default.
    pub fn with_state_dir_check_interval(mut self, interval: Duration) -> Self {
        self.state_dir_check_interval = interval;
        self
    }

    /// Bounds how long an Errand may take; injectable so tests exercise a
    /// Provider that never answers without waiting out the default.
    pub fn with_errand_timeout(mut self, timeout: Duration) -> Self {
        self.errand_timeout = timeout;
        self
    }

    /// Bounds how long making a new Managed Worktree waits on the Errand
    /// naming it; injectable so tests exercise a Provider that never answers
    /// without waiting out the default.
    pub fn with_worktree_naming_timeout(mut self, timeout: Duration) -> Self {
        self.worktree_naming_timeout = timeout;
        self
    }

    /// Shortens the seconds a Broker wait's timeout counts, so a test sees a
    /// wait time out, and its bounds kept, at millisecond scale.
    pub fn with_broker_wait_second(mut self, second: Duration) -> Self {
        self.broker_wait_second = second;
        self
    }

    pub fn with_subagent_inactivity_second(mut self, second: Duration) -> Self {
        self.subagent_inactivity_second = second;
        self
    }

    /// Sets how often a Broker wait still waiting reports progress.
    pub fn with_broker_wait_progress_interval(mut self, interval: Duration) -> Self {
        self.broker_wait_progress_interval = interval;
        self
    }
    /// Bounds how long a Broker call waits to be told who made it, so a test
    /// sees one nobody can be named for refused without waiting out the default.
    pub fn with_broker_call_placed_within(mut self, within: Duration) -> Self {
        self.broker_call_placed_within = within;
        self
    }
    /// Bounds how long a Sidekick's Clone may run; injectable so a test sees
    /// one refused for the time it took without waiting out the default.
    pub fn with_workspace_clone_timeout(mut self, timeout: Duration) -> Self {
        self.workspace_clone_timeout = timeout;
        self
    }
    /// Bounds how long a stopping Server waits for its Clones to settle;
    /// injectable so a test sees a stop wait on one, or not, without
    /// waiting out the default.
    pub fn with_workspace_clone_settle(mut self, settle: Duration) -> Self {
        self.workspace_clone_settle = settle;
        self
    }

    /// Evicts a Session tree's histories once it has gone unused for
    /// `idle`, looking every `interval`; injectable so tests see a tree
    /// evicted and read back without waiting out the defaults.
    pub fn with_session_eviction(mut self, idle: Duration, interval: Duration) -> Self {
        self.session_idle_eviction = idle;
        self.session_eviction_interval = interval;
        self
    }

    /// Sets how long after it was last uploaded or bound an Attachment is
    /// left in place even once no Session references it, before a Session's
    /// deletion or the orphan sweep may reclaim it.
    pub fn with_attachment_grace(mut self, grace: Duration) -> Self {
        self.attachment_grace = grace;
        self
    }

    /// Sets how long one Agent Message's files, or one Tool Call's, are given
    /// together to be read as its Pictures.
    pub fn with_picture_file_reading(mut self, within: Duration) -> Self {
        self.picture_file_reading = within;
        self
    }

    /// Sets how long a quiet Server waits between sweeps of orphaned
    /// Attachments.
    pub fn with_attachment_sweep_interval(mut self, interval: Duration) -> Self {
        self.attachment_sweep_interval = interval;
        self
    }

    /// Sets how long a Session storage refused to save waits before an idle
    /// storage writer tries it again.
    pub fn with_save_retry_interval(mut self, interval: Duration) -> Self {
        self.save_retry_interval = interval;
        self
    }

    /// Sets the clock an Attachment's grace and the sweep interval are
    /// measured by, and that a Sidekick's listing of Sessions settles them
    /// against.
    pub fn with_clock(mut self, clock: ServerClock) -> Self {
        self.clock = clock;
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentOutput {
    MessageStarted {
        message_id: MessageId,
        turn_id: TurnId,
    },
    MessageDelta {
        message_id: MessageId,
        content: String,
    },
    MessageCompleted {
        message_id: MessageId,
    },
    Activity {
        activity: Activity,
    },
}

#[derive(Clone)]
pub struct AgentOutputSink {
    session_events: SessionEventSink,
}

impl AgentOutputSink {
    pub async fn emit(&self, session_id: SessionId, output: AgentOutput) -> Result<SessionUpdate> {
        let change = match output {
            AgentOutput::MessageStarted {
                message_id,
                turn_id,
            } => SessionChange::MessageAdded {
                message: Message {
                    id: message_id,
                    turn_id,
                    role: MessageRole::Agent,
                    status: MessageStatus::Streaming,
                    content: String::new(),
                    model: None,
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                    pictures: Vec::new(),
                    truncated: false,
                    author: None,
                },
            },
            AgentOutput::MessageDelta {
                message_id,
                content,
            } => SessionChange::MessageContentAppended {
                message_id,
                content,
            },
            AgentOutput::MessageCompleted { message_id } => {
                SessionChange::MessageCompleted { message_id }
            }
            AgentOutput::Activity { activity } => SessionChange::ActivityAdded { activity },
        };
        if *self.session_events.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        let _in_use = self.session_events.sessions.hydrate(session_id).await?;
        if *self.session_events.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        self.session_events
            .sessions
            .publish_agent_output(session_id, change)
    }

    pub async fn continuation_boundary(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
    ) -> Result<Vec<crate::protocol::Prompt>> {
        if *self.session_events.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        let _in_use = self.session_events.sessions.hydrate(session_id).await?;
        if *self.session_events.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        self.session_events
            .sessions
            .continuation_boundary(session_id, turn_id)
    }
}

pub struct RunningServer {
    descriptor: RuntimeDescriptor,
    session_events: SessionEventSink,
    shutdown: ShutdownController,
    serving: ServingController,
    wsl: crate::wsl::WslSupervisor,
    workspace_discovery: watch::Receiver<bool>,
    /// What a Workspace listing has read behind its answer.
    workspace_reads: WorkspaceReads,
    /// How many outlines of its Session trees this Server has served.
    outlines_served: Arc<std::sync::atomic::AtomicU64>,
    /// Number of local preview, preparation and redemption calls. Never records invite contents.
    invite_requests: Arc<std::sync::atomic::AtomicU64>,
    visual_previews: crate::visual_preview::VisualPreviewService,
    task: JoinHandle<Result<()>>,
    /// The Server's operations, which a test in the crate performs directly
    /// where no route yet reaches one.
    #[cfg(test)]
    operations: SessionOperations,
    /// What the Server knows of pull requests, which a test in the crate sets
    /// as a read of the Forge would have left it.
    #[cfg(test)]
    pull_requests: pull_requests::PullRequests,
}

/// What a Workspace listing has read behind its answer (ADR 0052).
struct WorkspaceReads {
    /// What discovers the Workspace Roots into the Workspace Registry.
    discovery: root_discovery::RootDiscovery,
    /// What reads where each Registry entry is presented.
    standing: registry_standing::RegistryStanding,
}

#[derive(Clone)]
pub struct SessionEventSink {
    sessions: SessionStore,
    lifecycle: watch::Receiver<LifecycleState>,
}

impl SessionEventSink {
    pub async fn publish(
        &self,
        session_id: SessionId,
        changes: Vec<SessionChange>,
    ) -> Result<SessionUpdate> {
        if *self.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        let _in_use = self.sessions.hydrate(session_id).await?;
        if *self.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        self.sessions.publish(session_id, changes)
    }

    /// Tells the Peer owning the remote brokered Subagent `session_id` here
    /// `event` on its `brokered-events` stream, as this Server tells it what
    /// it raises there; so a test stands this Server in for one newer than
    /// its Peer, telling an event of a kind the Peer does not know.
    pub fn tell_owning_peer(
        &self,
        session_id: SessionId,
        event: crate::protocol::BrokeredSubagentEvent,
    ) -> Result<()> {
        if *self.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        anyhow::ensure!(
            self.sessions.tell_owning_peer(session_id, event),
            "no Peer owns the Session {session_id} here"
        );
        Ok(())
    }

    /// Tells the Clients subscribed to the tree `session_id` belongs to
    /// `change`, at its next revision, as this Server tells them each change
    /// to it; so a test stands this Server in for one newer than its
    /// Clients, telling a change of a kind they do not know.
    pub fn announce_tree_change(
        &self,
        session_id: SessionId,
        change: crate::protocol::SubagentTreeChange,
    ) -> Result<()> {
        if *self.lifecycle.borrow() != LifecycleState::Ready {
            anyhow::bail!("server is not accepting Session updates");
        }
        anyhow::ensure!(
            self.sessions.announce_tree_change(session_id, change),
            "no Client follows the tree of the Session {session_id}"
        );
        Ok(())
    }
}

impl RunningServer {
    /// Count of private-invite requests handled here, including refused requests.
    pub fn invite_requests(&self) -> u64 {
        self.invite_requests
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Startup Workspace discovery runs behind readiness. Resolves once every
    /// persisted Session has been regrouped, the startup scan of the
    /// Workspace Roots has finished or been waited on for
    /// `root_discovery_wait`, whichever comes first — so a Root still being
    /// scanned may go on being discovered after this resolves — and the
    /// Workspace Registry has been brought in step with the disk and the
    /// Roots, its readings waited on no longer than that bound either; or once
    /// discovery was abandoned for shutdown. The first Reclaim pass waits on
    /// the same signal, so it waits for the regrouping in full but for the
    /// Roots no longer than that bound.
    pub async fn workspace_discovery_settled(&self) {
        let mut discovery = self.workspace_discovery.clone();
        let _ = discovery.wait_for(|settled| *settled).await;
    }

    /// For tests: resolves once the Workspace Roots have been discovered
    /// into the Workspace Registry and every entry's directory read, as a
    /// listing has them done behind its answer (ADR 0052), so a listing
    /// asked after says what they found — as a listing said when it waited
    /// on them. Neither is waited on past `root_discovery_wait`.
    pub async fn workspace_listing_caught_up(&self) {
        let WorkspaceReads {
            discovery,
            standing,
        } = &self.workspace_reads;
        // A scan still running may have read the Roots before whatever the
        // caller is catching up with changed them, so it is joined and let
        // finish first, and a fresh one begun after it, a scan only moments
        // old reused as a listing reuses it.
        discovery.settled(discovery.discover()).await;
        discovery.settled(discovery.discover()).await;
        // Likewise the check still reading the entries, then a fresh one.
        standing.check().await;
        standing.check().await;
    }
    pub fn descriptor(&self) -> &RuntimeDescriptor {
        &self.descriptor
    }

    /// Server-owned unpublished visual preview store and service.
    pub fn visual_previews(&self) -> &crate::visual_preview::VisualPreviewService {
        &self.visual_previews
    }

    #[cfg(test)]
    pub(crate) fn operations(&self) -> &SessionOperations {
        &self.operations
    }

    pub fn session_event_sink(&self) -> SessionEventSink {
        self.session_events.clone()
    }

    pub fn agent_output(&self) -> AgentOutputSink {
        AgentOutputSink {
            session_events: self.session_events.clone(),
        }
    }

    /// The address currently owned by the opt-in Serving listener. `None`
    /// means Serving is disabled, its listener is turned off — the Server
    /// then reached through its Relays alone — or its requested address
    /// could not be bound.
    pub fn serving_address(&self) -> Option<std::net::SocketAddr> {
        self.serving.address()
    }

    /// Transport-agnostic seam mounting this Server's shared Pairing Axum/Tower
    /// application, peer eligibility, identity signer, and revocation lifecycle.
    pub fn serving_transport_seam(&self) -> ServingTransportSeam {
        self.serving.transport_seam()
    }

    /// The open `Way::Wsl` this Server is listening on, if WSL serving is active.
    pub fn wsl_way(&self) -> Option<crate::protocol::Way> {
        self.serving.wsl_way()
    }

    /// Enables host-only WSL serving in channel-local `data_dir` state,
    /// allocating and persisting a deterministic collision-free vsock port.
    pub async fn enable_wsl_serving(&self, scope: crate::serving::WslPortScope<'_>) -> Result<u32> {
        let port = self.serving.enable_wsl_serving(scope).await?;
        self.wsl.notify_watcher();
        Ok(port)
    }

    /// Disables host-only WSL serving in channel-local `data_dir` state.
    pub async fn disable_wsl_serving(&self) -> Result<()> {
        self.serving.disable_wsl_serving().await?;
        self.wsl.notify_watcher();
        Ok(())
    }

    /// Updates this Server's active Windows WSL2 `VmId` and re-binds its
    /// `AF_HYPERV` listener when WSL serving is active.
    pub async fn rebind_wsl_vm_id(&self, vm_id: Option<crate::pairing::VmId>) -> Result<()> {
        self.serving.rebind_wsl_vm_id(vm_id).await
    }

    /// This Server's Windows WSL2 supervisor (lazy wake gate, keepalive
    /// anchors, distro record store, and zero-wake `VmId` watcher).
    pub fn wsl_supervisor(&self) -> &crate::wsl::WslSupervisor {
        &self.wsl
    }

    /// How many outlines of its Session trees this Server has served — each
    /// a Peer's Server reading one to follow the work its Sidekick set going
    /// here — so how often Peers read it can be seen.
    pub fn outlines_served(&self) -> u64 {
        self.outlines_served
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub async fn shutdown(self) -> Result<()> {
        self.request_shutdown();
        self.task.await.context("server task panicked")?
    }

    /// Runs until the Server stops, whether a client asked it to or the
    /// operating system did through one of `signals`. A signal is answered
    /// exactly as a client's stop request is: the Providers are stopped and
    /// take their process trees down with them, storage is flushed, and the
    /// election let go, all within the stop's deadline and overrun
    /// ([`ServerTimings::shutdown_deadline`]). A second signal is the
    /// process's to answer, not the Server's ([`ProcessCutoff`]).
    pub async fn run_until_signalled(mut self, mut signals: ShutdownSignals) -> Result<()> {
        tokio::select! {
            biased;
            stopped = &mut self.task => stopped.context("server task panicked")?,
            signal = signals.next() => {
                tracing::info!(signal, "shutdown signal received");
                self.request_shutdown();
                // Held while the Server stops, so the signals it no longer
                // waits on are absorbed rather than left to their default
                // action.
                let _signals = signals;
                self.task.await.context("server task panicked")?
            }
        }
    }

    /// Calls `began` with the moment this Server began stopping, once it
    /// has — at once, should it have already. Called from wherever the stop
    /// begins, so it must not wait on anything.
    pub fn on_stopping(&self, began: impl FnOnce(std::time::Instant) + Send + 'static) {
        self.shutdown.on_stopping(Box::new(began));
    }

    fn request_shutdown(&self) {
        self.shutdown.request(ServerShutdown {
            instance_id: self.descriptor.identity.instance_id,
            reason: ShutdownReason::Manual,
        });
    }
}

#[derive(Clone)]
struct ShutdownController {
    lifecycle: watch::Sender<LifecycleState>,
    shutdown_intent: watch::Sender<Option<ServerShutdown>>,
    shutdown: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    provider_shutdown: watch::Sender<bool>,
    /// When this Server began stopping: when the Providers were first told
    /// to, which a stop's deadline counts from.
    stopping_since: watch::Sender<Option<Instant>>,
    /// What is told as this Server begins stopping, until it has.
    stopping_hooks: Arc<Mutex<Vec<StoppingHook>>>,
    provider_updates: ProviderUpdateGate,
    shutdown_grace: Duration,
    /// Where a Manual stop of this Server is recorded for the Channel.
    last_stop_path: PathBuf,
    /// This Server's hold on the Channel's election, which a write of its
    /// stop's record keeps hold of while it runs, and which, once gone, no
    /// record is written without (`election::Holding`).
    election: std::sync::Weak<election::Holding>,
    /// How recording this Server's Manual stop has gone, for the clients
    /// that asked for it.
    stop_record: watch::Sender<StopRecordState>,
}

/// Told the moment a Server began stopping, once it has.
type StoppingHook = Box<dyn FnOnce(std::time::Instant) + Send>;

/// How far a Server has got with recording its own Manual stop.
#[derive(Clone, Debug)]
enum StopRecordState {
    /// No Manual stop of this Server is being recorded: it is not stopping,
    /// or stops for a Replacement or for no longer standing for its Channel.
    Unrecorded,
    Recording,
    Recorded,
    /// The record could not be written, for this reason.
    Failed(String),
}

impl ShutdownController {
    fn lifecycle(&self) -> LifecycleState {
        self.lifecycle.borrow().clone()
    }

    fn subscribe_to_intent(&self) -> watch::Receiver<Option<ServerShutdown>> {
        self.shutdown_intent.subscribe()
    }

    /// Attaches a lifecycle stream to this Server's shutdown intent, or
    /// `None` where the Server is not Ready or is already stopping. The
    /// stream is subscribed before the Server is looked at, so a stop
    /// accepted at any moment reaches it: before the look, the look finds
    /// it; after, it arrives as a change. Looked at first, a stop accepted in
    /// between would be a value the subscription had already seen, and a
    /// stream waiting for it to change would hold the graceful stop up.
    fn attach_lifecycle_stream(&self) -> Option<watch::Receiver<Option<ServerShutdown>>> {
        self.attach_lifecycle_stream_after(|| {})
    }

    /// Attaches as [`Self::attach_lifecycle_stream`] does, running
    /// `meanwhile` between subscribing and looking — where a stop may be
    /// accepted at any moment — so a test can accept one there.
    fn attach_lifecycle_stream_after(
        &self,
        meanwhile: impl FnOnce(),
    ) -> Option<watch::Receiver<Option<ServerShutdown>>> {
        let intent = self.subscribe_to_intent();
        meanwhile();
        let stopping = intent.borrow().is_some();
        (self.lifecycle() == LifecycleState::Ready && !stopping).then_some(intent)
    }

    /// Stops the Server for `request`, the first request to stop it being
    /// the one that counts. A Manual stop is recorded as the Channel's last
    /// before the Server lets the Channel go, so that no Server launched
    /// before it serves the Channel afterwards (`election`); a Replacement is
    /// not, since its successor is waiting to take the Channel.
    fn request(&self, request: ServerShutdown) {
        self.begin(request, true);
    }

    /// Stops a Server that no longer stands for its Channel. Its stop is
    /// Manual to its clients but recorded for no Channel: the state
    /// directory it was elected in is gone, or now another Server's.
    fn stand_down(&self, request: ServerShutdown) {
        self.begin(request, false);
    }

    /// Waits for the Manual stop this Server has accepted to be recorded,
    /// answering why it could not be — for every client asking, the first
    /// or any after it, so all of them hear the one outcome. Answers at once
    /// where no Manual stop is being recorded — the first stop accepted was
    /// a Replacement, or this Server no longer stands for its Channel —
    /// since a stop is decided by the first request alone.
    async fn manual_stop_recorded(&self) -> std::result::Result<(), String> {
        let mut state = self.stop_record.subscribe();
        let settled = state
            .wait_for(|state| !matches!(state, StopRecordState::Recording))
            .await
            .map(|state| state.clone());
        match settled {
            Ok(StopRecordState::Failed(reason)) => Err(reason),
            Ok(_) => Ok(()),
            Err(_) => Err("this server stopped before its stop was recorded".to_owned()),
        }
    }

    fn begin(&self, request: ServerShutdown, stands_for_channel: bool) {
        let record = (stands_for_channel && request.reason == ShutdownReason::Manual)
            .then(|| (self.last_stop_path.clone(), request.instance_id));
        let shutdown = {
            let mut sender = self
                .shutdown
                .lock()
                .expect("shutdown sender lock is not poisoned");
            let Some(shutdown) = sender.take() else {
                return;
            };
            // Published before the sender's lock is let go, so a request that
            // finds the stop already accepted also finds it being recorded,
            // and waits on its outcome rather than reporting a success the
            // record may yet fail.
            if record.is_some() {
                self.stop_record.send_replace(StopRecordState::Recording);
            }
            shutdown
        };
        tracing::info!(reason = ?request.reason, "server shutdown accepted");
        // Taken here, as the stop is accepted, while the Server still holds
        // the election: a stop accepted only once it has let the election go
        // records nothing.
        let record = record.map(|record| (record, self.election.upgrade()));
        let stop_record = self.stop_record.clone();
        self.lifecycle.send_replace(LifecycleState::Stopping);
        self.shutdown_intent.send_replace(Some(request));
        self.stop_providers();
        let grace = self.shutdown_grace;
        tokio::spawn(async move {
            // The record is flushed before the listener closes, so before the
            // descriptor is removed and the lock let go. A client asking for the stop
            // is answered only once it is, and told it failed where it could
            // not be written; the Server stops either way, as it was asked.
            // The write holds the election while it runs, so should it
            // outlast the stop's deadline and overrun, the election is let go
            // only once it is done, or as the process ends.
            let recorded = async move {
                let Some(((path, instance_id), elected)) = record else {
                    return;
                };
                let Some(elected) = elected else {
                    stop_record.send_replace(StopRecordState::Failed(
                        "this server had let the channel go before its stop was accepted"
                            .to_owned(),
                    ));
                    return;
                };
                let recorded = match write_while_elected(elected, "shaman-stop-record", move || {
                    crate::runtime::record_stop(&path, instance_id)
                }) {
                    Ok(answer) => match answer.await {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(error)) => Err(format!("{error:#}")),
                        Err(_) => {
                            Err("the thread recording the stop ended without answering".to_owned())
                        }
                    },
                    Err(error) => Err(format!("could not begin recording the stop: {error}")),
                };
                let state = match recorded {
                    Ok(()) => StopRecordState::Recorded,
                    Err(reason) => {
                        tracing::error!(
                            "could not record this manual stop, so a server launched before it \
                             may serve the channel once this one has stopped: {reason}"
                        );
                        StopRecordState::Failed(reason)
                    }
                };
                // Settled only where the Server has not given up on it first.
                stop_record.send_if_modified(|current| {
                    let recording = matches!(current, StopRecordState::Recording);
                    if recording {
                        *current = state;
                    }
                    recording
                });
            };
            // Keep health and existing streams available briefly so the accepted response and
            // final authenticated intent can reach clients before graceful transport closure.
            tokio::join!(recorded, tokio::time::sleep(grace));
            let _ = shutdown.send(());
        });
    }

    /// Tells the Providers to stop, starting the stop's clock where it has
    /// not started yet: a stop counts from when the Providers are first told,
    /// as it is accepted or, should the local API fail first, as the Server
    /// finds it has.
    fn stop_providers(&self) {
        let began = Instant::now();
        let first = self.stopping_since.send_if_modified(|since| {
            let first = since.is_none();
            if first {
                *since = Some(began);
            }
            first
        });
        if first {
            // Taken once the moment is published, under the lock a hook is
            // added by, so a hook is either taken here or added only once it
            // can see the moment, and is told either way.
            let hooks = std::mem::take(
                &mut *self
                    .stopping_hooks
                    .lock()
                    .expect("stopping hooks lock is not poisoned"),
            );
            for hook in hooks {
                hook(began.into_std());
            }
        }
        self.provider_shutdown.send_replace(true);
    }

    /// Tells `hook` the moment this Server began stopping, once it has.
    fn on_stopping(&self, hook: StoppingHook) {
        let mut hooks = self
            .stopping_hooks
            .lock()
            .expect("stopping hooks lock is not poisoned");
        match self.stopping_since() {
            Some(began) => {
                drop(hooks);
                hook(began.into_std());
            }
            None => hooks.push(hook),
        }
    }

    /// When this Server began stopping, once it has.
    fn stopping_since(&self) -> Option<Instant> {
        *self.stopping_since.borrow()
    }

    /// Runs `graceful` until it finishes, or until `deadline` has passed
    /// since this Server began stopping, whichever comes first: `None` where
    /// the deadline came first, `graceful` then dropped unfinished.
    async fn by_deadline<T>(
        &self,
        deadline: Duration,
        graceful: impl Future<Output = T>,
    ) -> Option<T> {
        let mut since = self.stopping_since.subscribe();
        let expired = async move {
            let began = since
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|since| *since);
            match began {
                Some(began) => tokio::time::sleep_until(began + deadline).await,
                // The clock lives as long as this controller does.
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            finished = graceful => Some(finished),
            () = expired => None,
        }
    }

    /// Waits, until `until` at the latest, for this Server's Manual stop to
    /// be recorded, since the record is what keeps a Server launched before
    /// the stop from serving after it. One still being written by then is
    /// given up on and any client still waiting is told the stop failed; the
    /// write itself holds the election until it is done, so it lands before
    /// any successor is elected, or — should the process end first — not at
    /// all.
    async fn settle_stop_record(&self, until: Instant) {
        let mut state = self.stop_record.subscribe();
        let settled = tokio::time::timeout_at(
            until,
            state.wait_for(|state| !matches!(state, StopRecordState::Recording)),
        )
        .await
        .is_ok_and(|settled| settled.is_ok());
        if settled {
            return;
        }
        let reason = "the stop was still being recorded when this server's stop overran";
        let given_up = self.stop_record.send_if_modified(|current| {
            let recording = matches!(current, StopRecordState::Recording);
            if recording {
                *current = StopRecordState::Failed(reason.to_owned());
            }
            recording
        });
        if given_up {
            tracing::error!(
                "{reason}; the election is held until the record is written, and a server \
                 launched before the stop may serve the channel should this process end first"
            );
        }
    }

    /// Closes the gate Provider actors write Sessions through, without
    /// waiting on the updates already through it ([`Self::provider_updates_drained`]).
    /// Called only once every Provider has shut down, or been taken down: a stopping actor settles the Turn
    /// and Subagents it was running, and those settlements are the record the
    /// next process reads, so the gate must stay open for them and close
    /// before the storage writer does (ADR 0029).
    fn stop_provider_updates(&self) {
        self.provider_updates.stop();
    }

    /// Resolves once no Provider update is through the closed gate, so none
    /// is still writing Sessions as storage is flushed.
    async fn provider_updates_drained(&self) {
        self.provider_updates.drained().await;
    }
}

#[derive(Clone)]
struct LandingAgentSelectionStore {
    current: Arc<Mutex<Option<AgentSelection>>>,
    storage: StorageSink,
}

impl LandingAgentSelectionStore {
    fn new(current: Option<AgentSelection>, storage: StorageSink) -> Self {
        Self {
            current: Arc::new(Mutex::new(current)),
            storage,
        }
    }

    fn current(&self) -> Option<AgentSelection> {
        self.current
            .lock()
            .expect("landing Agent Selection lock is not poisoned")
            .clone()
    }

    fn confirm(&self, selection: AgentSelection) {
        let mut current = self
            .current
            .lock()
            .expect("landing Agent Selection lock is not poisoned");
        self.storage.save_landing_agent_selection(selection.clone());
        *current = Some(selection);
    }
}

/// Whether this Server has been onboarded, held where every attached
/// lifecycle stream watches it so each hears the moment it is.
#[derive(Clone)]
struct OnboardedStore {
    onboarded: Arc<watch::Sender<bool>>,
    storage: StorageSink,
    clock: ServerClock,
}

impl OnboardedStore {
    fn new(onboarded: bool, storage: StorageSink, clock: ServerClock) -> Self {
        Self {
            onboarded: Arc::new(watch::Sender::new(onboarded)),
            storage,
            clock,
        }
    }

    fn current(&self) -> bool {
        *self.onboarded.borrow()
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.onboarded.subscribe()
    }

    /// Records that this Server has been onboarded, telling every attached
    /// Client the first time it is; marking it again changes nothing.
    fn mark(&self) {
        self.onboarded.send_if_modified(|onboarded| {
            if *onboarded {
                return false;
            }
            self.storage.save_onboarded(self.clock.now());
            *onboarded = true;
            true
        });
    }
}

/// What every route is answered with. Each request is handed one of its own,
/// so it is only a way to the one thing all of them share, however much that
/// comes to hold.
#[derive(Clone)]
struct AppState(Arc<ServerParts>);

impl std::ops::Deref for AppState {
    type Target = ServerParts;

    fn deref(&self) -> &ServerParts {
        &self.0
    }
}

struct CachedConnectivityRevision {
    seq_triple: (u64, u64, u64),
    revision: u64,
}

/// The parts of a running Server its routes reach.
struct ServerParts {
    confirmations: std::sync::Mutex<std::collections::VecDeque<(Uuid, Confirmation)>>,
    remote_edits: std::sync::Mutex<
        std::collections::VecDeque<(crate::protocol::RemoteEdit, Result<(), String>)>,
    >,
    channel: Arc<str>,
    preparations: crate::source_control::PreparationStore,
    orphan_checks: reclaim::OrphanChecks,
    source_control: crate::source_control::SourceControlService,
    workspace_paths: crate::protocol::WorkspacePaths,
    /// The directory a relative path a Client sends without a base is read
    /// against, as the Server's configuration names it.
    current_dir: Option<PathBuf>,
    descriptor: Arc<RuntimeDescriptor>,
    sessions: SessionStore,
    providers: ProviderOrchestrator,
    /// The acts on Sessions, which the Session API's handlers only shape.
    operations: SessionOperations,
    model_catalog: ModelCatalogService,
    skill_catalog: SkillCatalogService,
    /// What a Peer last chose for a Session it begins here, and what one
    /// begun naming no Agent Selection starts under.
    landing_agent_selection: LandingAgentSelectionStore,
    landing_memory: landing_memory::LandingMemoryStore,
    onboarded: OnboardedStore,
    /// The loaded effective-settings view. A watch channel so every attached
    /// lifecycle stream re-pushes the snapshot when anything replaces it, which
    /// goes through [`SessionOperations::change_setting`] or the following of
    /// an outside edit beside it. It need not be what the Config Documents say
    /// now: an outside edit of most Settings waits for the next start.
    settings: Arc<watch::Sender<SettingsSnapshot>>,
    serving: ServingController,
    /// Unique non-zero epoch for this Server lifetime so loopback connectivity
    /// clients preserve a strict monotonic revision floor across reconnects to
    /// the same Server while accepting revision 1 from a restarted Server (`#1280`).
    local_connectivity_epoch: u64,
    /// Monotonic Server start instant used to stamp `TransportByteCounters::sampled_at_ms`
    /// for exact server-side rate intervals (`#1252`, `#1282`).
    local_connectivity_started_at: std::time::Instant,
    /// Latest connectivity snapshot revision published by this Server process,
    /// used by local delivery heartbeats so forward revision gaps are detected (`#1280`).
    local_connectivity_latest_revision: std::sync::atomic::AtomicU64,
    /// Shared per-server revision cache keyed by `(outgoing_seq, incoming_seq, tailscale_seq)`
    /// so concurrent local viewers share revision numbering while every read
    /// rebuilds fresh live connection ages and backup readiness from current
    /// transport timestamps (`#1280`, `#1288`).
    local_connectivity_cache: std::sync::Mutex<Option<CachedConnectivityRevision>>,
    /// Shared viewer-side remote topology hub so all open maps on this Server
    /// share one subscription per available authorised reporter and clear all
    /// remote state when the last map closes (`#1296`).
    remote_topology_hub: network_topology::SharedRemoteTopologyHub,
    /// Shared passive local Tailscale status observer, bounded independently of
    /// network map visibility (`#1288`).
    tailscale: Arc<crate::tailscale::TailscaleObserver>,
    /// Reporter-side registry of temporary opaque connection detail references
    /// scoped to viewer, active SSE subscription, and already-disclosed live
    /// connection (`#1298`).
    topology_detail_refs: network_topology::TopologyDetailRefRegistry,
    /// Count of owning streams. No challenge or owner identifier is broadcast.
    interactive_activity: watch::Sender<u32>,
    /// Experimental post-quantum interactive pairing bridge bound to
    /// `serving.subscribe_interactive_pairing()` (ADR-0118, #1144).
    interactive_pairing: crate::serving::pq_interactive::InteractivePairingBridge,
    /// Windows WSL2 supervisor owning lazy wake gating, anchors, and watcher.
    wsl: crate::wsl::WslSupervisor,
    /// Windows WSL2 orchestration service owning bootstrap, updates, and live snapshots.
    wsl_service: crate::wsl::WslService,
    /// The Relays this Server holds entries for, and its Logins at them.
    relays: crate::relays::RelayController,
    /// This Server's identity key, as it is administered.
    identity: crate::identity_admin::IdentityAdmin,
    shutdown: ShutdownController,
    timings: ServerTimings,
    /// Durable Session and published visual repository.
    storage: StorageRepository,
    /// The Attachments uploaded to this server, stored beside its Sessions.
    attachments: crate::attachments::AttachmentStore,
    /// The Workspace this Server owns, whose Sessions' Agents are Sidekicks.
    sidekick_workspace: crate::sidekick::SidekickWorkspace,
    /// Reads, each apart, where a Workspace worked in, or the directory
    /// fallen back on, resolves to for a Client opening with no directory of
    /// its own (see [`resolve_recent_workspace`]).
    recent_workspace_reads: Arc<reads_apart::ReadsApart>,
    /// How many outlines of its Session trees this Server has served.
    outlines_served: Arc<std::sync::atomic::AtomicU64>,
    /// Number of local preview, preparation and redemption calls. Never records invite contents.
    invite_requests: Arc<std::sync::atomic::AtomicU64>,
    /// The rates its Providers price their Models at today, from which
    /// Insights estimates what caching saved.
    cache_rates: crate::provider::HostedCacheRates,
    /// The updater, the one live owner of update activity for the Channel.
    updates: updates::UpdateService,
    /// The Forge Hosts this Server reaches (ADR-0109).
    forge: crate::forge::Forge,
    /// The Issue Trackers this Server reaches through them (ADR-0110).
    issues: crate::issues::IssueTrackers,
    /// The Saved Views its user keeps on it.
    saved_views: crate::storage::SavedViews,
    /// The pull requests it reads and checks out, and which each branch has.
    pull_requests: pull_requests::PullRequests,
    /// The stacked git actions it runs.
    git_actions: git_actions::GitActions,
}

/// What every way of spawning a Server answers: a launch that, once polled,
/// starts the Server. Each takes the Channel's last Manual stop as the one
/// it follows as it is called, before it does anything else or is ever
/// polled, so however long it then takes to reach the election it is held to
/// every stop made after it was asked for (`election`).
pub trait ServerLaunch: Future<Output = Result<RunningServer>> + Send + 'static {}

impl<F: Future<Output = Result<RunningServer>> + Send + 'static> ServerLaunch for F {}

pub fn spawn(config: ServerConfig) -> impl ServerLaunch {
    let config = election::follow_last_stop(config);
    let runtimes = built_in_runtimes(config.data_dir());
    spawn_with_providers(config, runtimes)
}

pub fn spawn_with_provider(
    config: ServerConfig,
    runtime: Arc<dyn ProviderRuntime>,
) -> impl ServerLaunch {
    spawn_with_providers(config, vec![runtime])
}

pub fn spawn_with_providers(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
) -> impl ServerLaunch {
    spawn_with_providers_and_timings(config, runtimes, ServerTimings::default())
}

pub fn spawn_with_timings(config: ServerConfig, timings: ServerTimings) -> impl ServerLaunch {
    let config = election::follow_last_stop(config);
    let runtimes = built_in_runtimes(config.data_dir());
    spawn_with_providers_and_timings(config, runtimes, timings)
}

/// Spawns the Server a user runs, as the `shaman` binary does: over the
/// built-in Native Providers, under `timings`, and finding the ACP Providers
/// installed on this machine once it has started. Every other way of spawning
/// a Server hosts only what it is handed and looks at nothing on the machine
/// it runs on, so a test's Server finds nothing its developer installed.
pub fn spawn_on_this_machine(
    config: ServerConfig,
    mut timings: ServerTimings,
) -> impl ServerLaunch {
    let config = election::follow_last_stop(config);
    if timings.tailscale_provider.is_none() {
        timings.tailscale_provider = Some(SharedTailscaleStatusProvider(Arc::new(
            crate::tailscale::SystemTailscaleProvider::default(),
        )));
    }
    if timings.tailscale_route_inspector.is_none() {
        timings.tailscale_route_inspector = Some(SharedTailscaleRouteInspector(Arc::new(
            crate::tailscale::SystemTailscaleRouteInspector::default(),
        )));
    }
    let pricing = Arc::new(crate::pricing::PricingSource::new(config.data_dir()));
    let runtimes = crate::provider::built_in_runtimes_priced_by(pricing.clone());
    let machine = crate::provider::detection::Machine::this_one(config.home_dir());
    spawn_over(
        config,
        runtimes,
        timings,
        Arc::new(crate::source_control::GitSourceControl::default()),
        Some(machine),
        Some(pricing),
    )
}

pub fn spawn_with_provider_and_timings(
    config: ServerConfig,
    runtime: Arc<dyn ProviderRuntime>,
    timings: ServerTimings,
) -> impl ServerLaunch {
    spawn_with_providers_and_timings(config, vec![runtime], timings)
}

pub fn spawn_with_providers_and_timings(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
) -> impl ServerLaunch {
    spawn_with_source_control(
        config,
        runtimes,
        timings,
        Arc::new(crate::source_control::GitSourceControl::default()),
    )
}

/// Installs source control through its own interface, independent of Agent Providers.
pub fn spawn_with_source_control(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
    source_control: Arc<dyn crate::source_control::SourceControl>,
) -> impl ServerLaunch {
    spawn_over(config, runtimes, timings, source_control, None, None)
}

/// Hosts `runtimes`, beside the ACP Providers found installed on `machine`
/// where it is given one to look at, every ACP Provider it hosts estimating
/// the Costs it does not report from `pricing` where it is given that. A test's
/// Server is given neither, so it never reaches models.dev.
fn spawn_over(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
    source_control: Arc<dyn crate::source_control::SourceControl>,
    machine: Option<crate::provider::detection::Machine>,
    pricing: Option<Arc<crate::pricing::PricingSource>>,
) -> impl ServerLaunch {
    let config = election::follow_last_stop(config);
    let registry = ProviderRegistry::probing_under(runtimes, config.data_dir(), pricing);
    start(config, registry, timings, source_control, machine)
}

/// Hosts whatever `registry` hosts, which changes while the Server runs: the
/// Providers the Config Documents define by hand are offered it as they are
/// put in force, beside whatever else is offered it.
pub fn spawn_with_registry_and_timings(
    config: ServerConfig,
    registry: ProviderRegistry,
    timings: ServerTimings,
) -> impl ServerLaunch {
    start(
        election::follow_last_stop(config),
        registry,
        timings,
        Arc::new(crate::source_control::GitSourceControl::default()),
        None,
    )
}

/// Starts a Server hosting what `registry` hosts, beside the ACP Providers
/// found installed on `machine`, where it is given one to look at. All it
/// holds on its way is on the heap, whoever awaits it, as every part of a
/// Server added to it makes it larger.
fn start(
    config: ServerConfig,
    registry: ProviderRegistry,
    timings: ServerTimings,
    source_control: Arc<dyn crate::source_control::SourceControl>,
    machine: Option<crate::provider::detection::Machine>,
) -> impl ServerLaunch {
    crate::program::on_the_heap(|| started(config, registry, timings, source_control, machine))
}

async fn started(
    config: ServerConfig,
    registry: ProviderRegistry,
    timings: ServerTimings,
    source_control: Arc<dyn crate::source_control::SourceControl>,
    machine: Option<crate::provider::detection::Machine>,
) -> Result<RunningServer> {
    {
        let mut seen = std::collections::HashSet::new();
        for runtime in registry.hosted().iter() {
            let provider = runtime.provider_id();
            anyhow::ensure!(
                seen.insert(provider.clone()),
                "server hosts Provider `{provider}` more than once"
            );
        }
    }
    config.create_private_runtime_dir()?;
    let sidekick_workspace = crate::sidekick::SidekickWorkspace::beside(config.data_dir())
        .context("locate the Sidekick Workspace")?;

    let lock =
        election::ElectionLock::open(&config.lock_path()).context("open server election lock")?;
    lock.take(timings.election_handoff)
        .await
        .context("another server already owns this channel")?;
    lock.confirm()?;
    election::confirm_not_stopped(&config)?;
    protect_current_user_file(&config.lock_path())?;
    let lock = Arc::new(lock);
    let standing_lock = Arc::downgrade(&lock);
    let holding = Arc::new(election::Holding::new(lock));
    let state_dir_check_interval = timings.state_dir_check_interval;
    let (shutdown_deadline, shutdown_overrun) =
        (timings.shutdown_deadline, timings.shutdown_overrun);

    let config_documents = ConfigDocuments::new(config.config_dir());
    let settings = Arc::new(watch::channel(SettingsSnapshot::default()).0);
    let opening_settings = config_documents.load();

    // What an update's helper that never finished left is resolved now, holding the election and before storage is
    // opened, so a database it was rolling back is put back first (ADR-0100). Where it put back an installed binary,
    // this process may not be the build installed now, so it ends, for the next launch to run the one that is; where
    // it could not resolve all of it, the database may be half put back, so no storage is opened over it.
    match crate::updater::sweep_unfinished_apply(
        &config.data_dir().join("updates"),
        config.data_dir(),
    ) {
        Ok(false) => {}
        Ok(true) => anyhow::bail!(
            "an update that never finished was put back; start Shaman again to run the version installed"
        ),
        Err(why) => anyhow::bail!(
            "an update that never finished could not be resolved, so the session database is left unopened: {why}"
        ),
    }
    let repository = StorageRepository::open(config.data_dir())
        .await
        .context("initialize Session repository")?
        .with_attachment_grace(timings.attachment_grace)
        .with_attachment_sweep_interval(timings.attachment_sweep_interval)
        .with_save_retry_interval(timings.save_retry_interval)
        .with_clock(timings.clock.clone());
    #[cfg(shaman_updater_test_override)]
    crate::updater::test_seam::fault_once_elected(config.data_dir()).await;
    let mut persisted_sessions = repository
        .load_sessions()
        .await
        .context("load persisted Sessions")?;
    // Uploads no stored Prompt or Message came to bind are reclaimed once
    // their grace period has passed; a failed sweep leaves them for the next.
    if let Err(error) = repository.sweep_orphaned_attachments().await {
        tracing::warn!("could not sweep orphaned Attachments at startup: {error}");
    }
    let persisted_landing_agent_selection = repository
        .landing_agent_selection()
        .await
        .context("load persisted landing Agent Selection")?;
    let persisted_onboarded = repository
        .onboarded()
        .await
        .context("load whether this Server has been onboarded")?;
    let remembered_model_catalog = repository
        .model_catalog()
        .await
        .context("load remembered Model Catalog")?;
    let workspaces = repository
        .workspaces()
        .await
        .context("load Workspace Icons and Descriptions")?;

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .context("bind loopback server")?;
    let address = listener.local_addr().context("read server address")?;
    let descriptor = RuntimeDescriptor::new(
        format!("http://{address}"),
        format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        ServerIdentity {
            instance_id: Uuid::new_v4(),
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            build_identity: match &timings.build_identity {
                Some(build) => build.clone(),
                None => build_identity::for_current_executable()?,
            },
        },
    );
    let (identity_keeping, identity_release_build) =
        if let Some(override_cfg) = timings.identity_test_override.clone() {
            (override_cfg.keeping, override_cfg.release_build)
        } else {
            (
                crate::serving::IdentityKeeping::for_this_machine(
                    config.channel(),
                    config.identity_store(),
                    config
                        .identity_strategy()
                        .map(crate::identity_admin::strategy_control_from_protocol),
                    timings.identity_store_timeout,
                    timings.identity_sign_timeout,
                ),
                crate::runtime::this_build_ships(),
            )
        };
    // Automatically retire pre-cutover legacy P-256 trust, peer-owned subagent
    // trees, outstanding remote delegations, and legacy consent BEFORE creating
    // or loading any post-quantum identity or opening Serving/Relay stores
    // (ADR-0117, Spec #1130).
    if matches!(
        crate::serving::legacy_migration::inspect_server_legacy_state(config.data_dir())?,
        crate::serving::legacy_migration::ServerLegacyInspection::Legacy(_)
    ) {
        let deleter = Arc::new(
            crate::serving::PlatformLegacyExternalKeyDeleter::for_this_machine(
                identity_keeping.store.clone(),
            ),
        );
        crate::serving::legacy_migration::retire_legacy_state_with_repository(
            config.data_dir(),
            &repository,
            persisted_sessions,
            workspaces.clone(),
            deleter,
        )
        .await?;
        persisted_sessions = repository
            .load_sessions()
            .await
            .context("reload Sessions after legacy identity retirement")?;
    }
    let identity = crate::serving::IdentityKey::kept_in(config.data_dir(), identity_keeping);
    let keepalive = crate::pairing::Keepalive {
        interval: timings.pairing_keepalive_interval,
        timeout: timings.pairing_keepalive_timeout,
    };
    let wsl_transport = timings
        .wsl_transport
        .as_ref()
        .map(|shared| shared.0.clone())
        .unwrap_or_else(crate::pairing::platform_wsl_transport);
    let direct_address_policy =
        if timings.allow_loopback_direct_ways || timings.pair_back_offers_loopback {
            crate::pairing::DirectAddressPolicy::ALLOWING_LOOPBACK
        } else {
            crate::pairing::DirectAddressPolicy::STANDARD
        };
    let mut serving = ServingController::new(
        identity,
        |identity| {
            let redeemer = crate::pairing::Redeemer::new(
                config.data_dir(),
                timings.pairing_protocol,
                identity,
                crate::pairing::RedeemerTimings {
                    invite_review_ttl: timings.invite_review_ttl,
                    handshake_timeout: timings.serving_handshake_timeout,
                    direct_head_start: timings.direct_head_start,
                    direct_retry_interval: timings.direct_retry_interval,
                    keepalive,
                    withdrawal_timeout: timings.remote_withdrawal_timeout,
                    told_relays_store_interval: timings.told_relays_store_interval,
                    direct_address_policy,
                },
            )?
            .with_awaited(
                timings.remote_requests_at_once,
                crate::serving::AWAITED_BODY_BYTES,
            )
            .with_direct_proxies(timings.direct_proxies.clone())
            .with_wsl_transport(wsl_transport.clone());
            Ok(if timings.byte_only_dialer_for_tests {
                redeemer
            } else {
                redeemer.with_direct_quic_dialer(Arc::new(shaman_quic::DirectH3Dialer::default()))
            })
        },
        timings.invite_ttl,
        descriptor.base_url.clone(),
        descriptor.token.clone(),
    )?
    .with_channel(config.channel())
    .with_handshake_timeout(timings.serving_handshake_timeout)
    .with_arrival_grace(timings.peer_request_arrival_grace)
    .with_pair_back_timings(
        timings.pair_back_invite_ttl,
        timings.pair_back_retry_interval,
    )
    .with_direct_address_refresh_interval(timings.direct_address_refresh_interval)
    .offering_loopback(timings.pair_back_offers_loopback)
    .with_keepalive(keepalive)
    .with_wsl_transport(wsl_transport);
    if let Some(scanner) = timings.direct_address_scanner.as_ref() {
        serving = serving.with_direct_address_scanner(scanner.0.clone());
    }
    let relays = crate::relays::RelayController::new(
        config.data_dir(),
        crate::paths::workspace_paths_from_home(config.home_dir().as_deref()),
        serving.clone(),
        crate::relays::RelayTimings {
            answer_timeout: timings.relay_answer_timeout,
            retry_initial: timings.relay_retry_initial,
            retry_max: timings.relay_retry_max,
            heartbeat_interval: timings.relay_heartbeat_interval,
            heartbeat_timeout: timings.relay_heartbeat_timeout,
        },
        descriptor.instance_id,
    )?;
    write_descriptor(&config.descriptor_path(), &descriptor)?;

    // After all fallible local-server setup, so an error returning from spawn
    // can never leave a detached Serving listener behind; still before any
    // Session starts, so the first Turn runs under the pinned Server Settings.
    let settings_adoption = operations::SettingsAdoption::new(
        config_documents,
        settings.clone(),
        registry.clone(),
        config.home_dir(),
        serving.clone(),
        relays.clone(),
    );
    let identity_admin = crate::identity_admin::IdentityAdmin::new(
        serving.identity_key(),
        serving.clone(),
        relays.clone(),
        crate::identity_admin::AdminRun {
            settings: Some(settings.subscribe()),
            release_build: identity_release_build,
            forget_budget: timings.identity_forget_budget,
        },
    );
    if let Err(error) = settings_adoption.adopt(&opening_settings).await {
        tracing::error!("could not adopt Serving settings at startup: {error:#}");
        identity_admin.note_startup_failure(&error);
    }
    if timings.enable_lan_discovery {
        serving.start_lan_discovery().await;
    }

    let (lifecycle, _) = watch::channel(LifecycleState::Starting);
    let (shutdown_intent, _) = watch::channel(None);
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (provider_shutdown, provider_shutdown_rx) = watch::channel(false);
    let provider_updates = ProviderUpdateGate::new();
    let shutdown = ShutdownController {
        lifecycle: lifecycle.clone(),
        shutdown_intent: shutdown_intent.clone(),
        shutdown: Arc::new(Mutex::new(Some(shutdown_tx))),
        provider_shutdown,
        stopping_since: watch::channel(None).0,
        stopping_hooks: Arc::default(),
        provider_updates: provider_updates.clone(),
        shutdown_grace: timings.shutdown_grace,
        last_stop_path: config.last_stop_path(),
        election: Arc::downgrade(&holding),
        stop_record: watch::channel(StopRecordState::Unrecorded).0,
    };
    // What this machine installed from the ACP Registry is offered before
    // any Session resumes, and what no install needs any longer is swept now
    // and as each retired runtime is let go. The Registry itself is read only
    // when asked for, never here.
    let acp_installs = crate::provider::AcpInstalls::new(
        config.data_dir(),
        registry.clone(),
        timings.acp_registry.clone(),
        timings.clock.clone(),
    );
    acp_installs.adopt_installed();
    acp_installs.sweep_as_runtimes_are_let_go(provider_shutdown_rx.clone());
    let attachment_store = crate::attachments::AttachmentStore::new(repository.clone());
    // Memories are read and written where a Sidekick asks for them, never
    // loaded here: they are no Session's, so nothing about one is hydrated.
    let memories = crate::memories::MemoryStore::new(repository.clone());
    // What this run's Clones make is recorded beside everything else, so
    // what one left when its Server died is what the next start removes.
    let clone_staging = crate::source_control::CloneStaging::new(Arc::new(repository.clone()));
    let remote_subagent_records = repository.clone();
    let saved_views = crate::storage::SavedViews::new(repository.clone());
    let (storage_writer, storage) = StorageWriter::spawn(repository.clone());
    let preparations = crate::source_control::PreparationStore::new(config.data_dir());
    let declaring = registry.clone();
    let sessions = SessionStore::new_with_cache_declarations(
        persisted_sessions,
        storage.clone(),
        preparations.resumable_sessions(),
        workspaces,
        Some(Arc::new(crate::provider::HostedCacheDeclarations::new(
            declaring,
        ))),
    )
    .with_settings(settings.subscribe())
    .with_provider_kinds(Arc::new(registry.clone()))
    .with_peer_ceilings(Arc::new(serving.posture_ceilings()))
    .with_sidekicks(sidekick_workspace.clone());
    // Every file read for a picture, a Message's or a Tool Call's, is read
    // on the same few threads.
    let picture_keeper =
        crate::pictures::PictureKeeper::new(attachment_store.clone(), timings.picture_file_reading);
    // A Message a restart settled as it built the store is read too.
    crate::pictures::MessagePictureReader::new(
        sessions.clone(),
        picture_keeper.clone(),
        config.home_dir(),
    )
    .spawn();
    operations::retire_landed_move_intents(&preparations, &sessions);
    let source_control = crate::source_control::SourceControlService::new(source_control)
        .with_sidekick_workspace(sidekick_workspace.clone())
        .with_clone_staging(clone_staging);
    let (clones_for_shutdown, clone_settle) =
        (source_control.clone(), timings.workspace_clone_settle);
    let root_discovery = root_discovery::RootDiscovery::new(
        Arc::new(root_discovery::RegistryScan::new(
            sessions.clone(),
            source_control.clone(),
            config.home_dir(),
            Some(sidekick_workspace.data_root().to_owned()),
            timings.root_discovery_wait,
        )),
        {
            let settings = settings.subscribe();
            Arc::new(move || settings.borrow().settings.workspace.roots.clone())
        },
        timings.root_discovery_memo,
        timings.root_discovery_wait,
        root_discovery::Monotonic::real(),
        provider_shutdown_rx.clone(),
    );
    let registry_standing = registry_standing::RegistryStanding::new(
        sessions.clone(),
        config.home_dir(),
        Some(sidekick_workspace.data_root().to_owned()),
        timings.root_discovery_wait,
    );
    // Persisted grouping is served at once; discovery regroups Sessions behind
    // readiness and publishes catalog changes, so a cold source control
    // system never delays the server's readiness. The Workspace Roots are
    // discovered once the Sessions are regrouped, so a Workspace a Session
    // is found working in is known by that Session rather than by its Root,
    // and waited on no longer than any discovery is. Before the Roots are
    // discovered, what was discovered under a Root taken away while the
    // Server was stopped is dropped with it, where the Config Document names
    // the Roots whole; once they are, the Registry is brought in step with
    // the disk, as it is behind every listing.
    let (workspace_discovery, workspace_discovery_rx) = watch::channel(false);
    {
        let sessions = sessions.clone();
        let source_control = source_control.clone();
        let root_discovery = root_discovery.clone();
        let registry_standing = registry_standing.clone();
        let roots_in_force = settings.subscribe();
        let mut shutdown = provider_shutdown_rx.clone();
        let sweep_within = timings.root_discovery_wait;
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut shutdown) => {
                    tracing::info!("Workspace discovery abandoned for shutdown");
                }
                () = async {
                    if let Err(error) = sessions.discover_workspaces(&source_control).await {
                        tracing::error!("Workspace discovery failed: {error:#}");
                    }
                    // What Clones of a run that died recorded and left is
                    // removed before the Roots are first discovered, waited
                    // on no longer than discovery is.
                    if tokio::time::timeout(sweep_within, source_control.sweep_abandoned_clones())
                        .await
                        .is_err()
                    {
                        tracing::debug!(
                            "what Clones of a Server no longer running left was still being \
                             removed as discovery began"
                        );
                    }
                    registry_standing.roots_at_start(roots_in_force).await;
                    let ticket = root_discovery.rediscover();
                    root_discovery.settled(ticket).await;
                    registry_standing.check().await;
                } => {}
            }
            workspace_discovery.send_replace(true);
        });
    }
    let reclaimer = reclaim::Reclaimer::new(
        sessions.clone(),
        source_control.clone(),
        preparations.clone(),
        settings.subscribe(),
        timings.worktree_reclaim_day,
    );
    reclaim::spawn(
        reclaimer.clone(),
        workspace_discovery_rx.clone(),
        provider_shutdown_rx.clone(),
        timings.clone(),
    );
    sessions.observe_checkouts(
        source_control.clone(),
        timings.checkout_observation_interval,
        provider_shutdown_rx.clone(),
    );
    let landing_agent_selection =
        LandingAgentSelectionStore::new(persisted_landing_agent_selection, storage.clone());
    let landing_memory =
        landing_memory::LandingMemoryStore::load(repository.clone(), serving.redeemer().clone())
            .await
            .context("load what the Landing remembers")?;
    let onboarded =
        OnboardedStore::new(persisted_onboarded, storage.clone(), timings.clock.clone());
    let errand_ledger = Arc::new(storage.clone());
    let model_catalog = ModelCatalogService::new(
        registry.clone(),
        settings.subscribe(),
        CatalogMemory {
            remembered: remembered_model_catalog,
            remember: Some(Arc::new(move |remembered| {
                storage.save_model_catalog(remembered);
            })),
        },
    );
    let naming = model_catalog.clone();
    sessions.name_effective_selections_by(Arc::new(move |selection| {
        naming.without_default_routing_tier(selection)
    }));
    let skill_catalog = SkillCatalogService::new(registry.clone(), settings.subscribe());
    // The Workspace Roots a Clone may go in are told apart from Shaman's own
    // data directory, which is none, alike for a Clone and for what a
    // Sidekick is told of them.
    let clone_roots = operations::CloneRoots::new(
        config.home_dir(),
        Some(sidekick_workspace.data_root().to_owned()),
        timings.root_discovery_wait,
    );
    let forge = {
        let settings = settings.subscribe();
        crate::forge::Forge::new(
            timings.forge.clone(),
            timings.clock.clone(),
            config.data_dir(),
            move || settings.borrow().settings.forge.clone(),
        )
    };
    let pull_requests = pull_requests::PullRequests::new(
        forge.clone(),
        source_control.clone(),
        sessions.clone(),
        crate::forge::BranchStatuses::new(timings.clock.clone(), timings.branch_statuses),
    );
    // How far each Agent reaches a Forge is read as it asks (ADR-0112).
    let forge_standing = broker::ForgeStanding::new(pull_requests.clone(), sessions.clone(), {
        let redeemer = serving.redeemer().clone();
        move || !redeemer.committed_remotes().is_empty()
    });
    // The Broker lives on this same loopback listener, and its endpoint is
    // handed only to Provider starts: never written into the runtime
    // descriptor, whose token grants the whole API (ADR 0034). Whether a
    // Provider start is a Sidekick's is read from the Sidekick Workspace
    // beside this Channel's data (ADR 0042).
    let broker_access = BrokerAccess::new(
        format!("{}{}", descriptor.base_url, broker::BROKER_PATH),
        settings.subscribe(),
        sidekick_workspace.clone(),
        memories.clone(),
    )
    .with_clone_roots(clone_roots.clone())
    .with_forge(forge_standing.clone());
    let providers = ProviderOrchestrator::new(
        registry.clone(),
        sessions.clone(),
        provider_shutdown_rx.clone(),
        provider_updates,
        settings.subscribe(),
        skill_catalog.clone(),
        source_control.clone(),
        timings.checkout_skill_timeout,
        timings.provider_stop_timeout,
        timings.provider_idle_shutdown,
        crate::provider::ScheduledCompactionTimings {
            lead: timings.scheduled_compaction_lead,
            margin: timings.scheduled_compaction_margin,
            wake_ahead: timings.scheduled_compaction_wake_ahead,
        },
        timings.clock.clone(),
        broker_access.clone(),
        attachment_store.clone(),
        picture_keeper,
    );
    // A Provider may know no prices until its harness has run, which is when
    // its catalog comes; a Lapse Penalty that found none is asked again then.
    tokio::spawn(
        sessions
            .clone()
            .ask_again_as_catalogs_change(model_catalog.subscribe(), provider_shutdown_rx.clone()),
    );
    // A scheduled Compaction no actor holds the wake of — its tree evicted,
    // or the Server restarted since it was armed — is woken for by the
    // Server, which first has each enabled Provider list its Models, as a
    // client connecting would: a Provider may know no prices until it has,
    // and a Lapse Penalty nobody can price is skipped. An ACP Provider, which
    // the asking would launch with no client reading, is left alone.
    providers.hold_scheduled_compaction_wakes({
        let model_catalog = model_catalog.clone();
        Arc::new(move || model_catalog.warm_unread())
    });
    // A tree gone unused is evicted with its Provider actors stopped, so the
    // sweep begins once there is an orchestrator to stop them.
    sessions.evict_idle_sessions(
        timings.session_idle_eviction,
        timings.session_eviction_interval,
        Arc::new(providers.clone()),
        provider_shutdown_rx.clone(),
    );
    // Errands are abandoned on the same signal that stops Provider work, so a
    // shutting-down server never waits on one and never resumes one. Each one
    // that reaches a Provider is recorded through the storage writer, timed
    // by the Server's clock (ADR 0057).
    let errands = ErrandRunner::new(
        registry.clone(),
        provider_shutdown_rx.clone(),
        settings.subscribe(),
        errand_ledger,
    )
    .with_timeout(timings.errand_timeout)
    .with_clock(timings.clock.clone());
    let derivation = Derivation::new(
        errands.clone(),
        model_catalog.clone(),
        sessions.clone(),
        settings.subscribe(),
        timings.worktree_naming_timeout,
    );
    // A Clone a Sidekick on a Peer asked for runs apart from its request,
    // until the stop begins, and the stop then waits for it to let go.
    let wsl_host = timings
        .wsl_host
        .as_ref()
        .map(|shared| shared.0.clone())
        .unwrap_or_else(|| {
            if timings.wsl_transport.is_some() {
                // Tests injecting a virtual `WslTransport` without a `WslHost`
                // must remain isolated from the host machine's real `wsl.exe`.
                Arc::new(crate::wsl::UnsupportedWslHost)
            } else {
                crate::wsl::platform_wsl_host(config.channel())
            }
        });
    let wsl = crate::wsl::WslSupervisor::new(
        config.channel(),
        config.data_dir(),
        wsl_host,
        Arc::new(serving.clone()),
        timings.wsl_supervisor.clone(),
    )?;
    // Zero-wake VmId watcher: never wakes a stopped VM, only polls
    // `wsl.exe --list --running --quiet` when WSL serving is enabled with no
    // active anchor or when a configured WSL2 Remote is stopped.
    wsl.spawn_watcher(provider_shutdown_rx.clone());

    let detached_clones = operations::DetachedClones::new(provider_shutdown_rx.clone());
    let orphan_checks = reclaim::OrphanChecks::new(reclaimer, provider_shutdown_rx.clone());
    let issues = {
        let source_control = source_control.clone();
        let sessions = sessions.clone();
        crate::issues::IssueTrackers::new(
            vec![Arc::new(crate::issues::github::GitHubIssues::new(
                forge.clone(),
                timings.clock.clone(),
            ))],
            timings.clock.clone(),
            // Every Workspace the Registry lists, one Cloned or discovered
            // but never worked in among them, each Repository as source
            // control last read it or as its entry presents it. One source
            // control has read that the Registry does not list is left out:
            // a Peer may have had it read.
            move || {
                let read = source_control.repositories();
                sessions
                    .listed_workspaces()
                    .iter()
                    .filter_map(|workspace| {
                        let repository = read
                            .iter()
                            .find(|repository| repository.id.workspace_id() == workspace.id)
                            .or(workspace.repository.as_deref())?;
                        Some(crate::issues::WorkspaceRepository {
                            metadata_directory: repository.metadata_directory.clone(),
                            workspace_id: workspace.id.clone(),
                        })
                    })
                    .collect()
            },
        )
    };
    let operations = SessionOperations::new(
        sessions.clone(),
        providers.clone(),
        source_control.clone(),
        preparations.clone(),
        orphan_checks.clone(),
        skill_catalog.clone(),
        model_catalog.clone(),
        attachment_store.clone(),
        landing_agent_selection.clone(),
        landing_memory.clone(),
        derivation,
        settings.subscribe(),
        registry.clone(),
        timings.checkout_skill_timeout,
        operations::WorkspaceCloning::new(
            clone_roots,
            timings.workspace_clone_timeout,
            detached_clones.clone(),
        ),
        sidekick_workspace.clone(),
        config.home_dir(),
        operations::RemoteReach::new(
            serving.redeemer().clone(),
            timings.remote_reach_timeout,
            timings.remote_reach_budget,
            timings.remote_worktree_timeout,
        )
        .with_wsl_supervisor(wsl.clone()),
        settings_adoption,
        acp_installs,
        root_discovery.clone(),
        registry_standing.clone(),
        memories,
        operations::RemoteFollowing::new(
            timings.remote_retry_interval,
            timings.sse_keepalive_interval,
            timings.remote_silence_limit,
            timings.remote_follow_limits,
        )
        .with_report_reads(
            timings.remote_report_read_interval,
            timings.remote_report_poll_interval,
        )
        .with_report_wake_grace(timings.remote_report_wake_grace),
        operations::RemoteSubagents::new(
            remote_subagent_records,
            operations::RemoteSubagentTimings {
                attempts: timings.remote_subagent_attempts,
                attempt_interval: timings.remote_subagent_attempt_interval,
                retry: timings.remote_retry_interval,
                retry_max: timings.remote_subagent_retry_max,
                silence_limit: timings.remote_silence_limit,
                // What was last heard of each is recorded no later than a
                // retry interval after.
                write_delay: timings.remote_retry_interval,
            },
        ),
    );
    let operations = match machine {
        Some(machine) => {
            let operations =
                operations.with_provider_detection(operations::ProviderDetection::new(
                    machine,
                    registry.clone(),
                    operations::ProviderRemovals::new(registry.clone(), sessions.clone()),
                    settings.subscribe(),
                    timings.provider_detection_timeout,
                ));
            // The ACP Providers installed here are found beside the start,
            // starting none of them, so a `PATH` directory on a mount gone
            // quiet holds nothing up: each is offered once it is found.
            let detecting = operations.clone();
            tokio::spawn(async move { detecting.rescan_detected_providers().await });
            operations
        }
        None => operations,
    };
    let operations = operations
        .with_issues(issues.clone(), timings.issue_read_budget)
        .with_pull_requests(forge.clone(), timings.pull_request_read_budget);
    // A pending Move settles as its Session's Turn does, asked for by that
    // Session's Provider actor, and as this Server starts.
    let (move_settlements, asked_move_settlements) = tokio::sync::mpsc::unbounded_channel();
    providers.settle_moves_through(move_settlements, timings.move_continuation_grace);
    operations.settle_pending_moves(asked_move_settlements, provider_shutdown_rx.clone());
    operations.follow_config_documents(
        timings.config_document_check_interval,
        provider_shutdown_rx.clone(),
    );
    // The brokered Subagents this Server's Sessions spawned on Remotes are
    // driven from the start, as their Remotes are owed what they are.
    let driven_remote_subagents = operations.drive_remote_subagents(provider_shutdown_rx.clone());
    // A Broker Tool spawning a Subagent starts that Subagent's Provider actor
    // through the same orchestrator every other Session's runs on, one
    // reading a Subagent reads it from the same Session store, and a
    // Sidekick's act on a Session is the very operation a Client's request
    // performs.
    let wsl_shutdown = provider_shutdown_rx.clone();
    let update_shutdown = provider_shutdown_rx.clone();
    let git_action_shutdown = provider_shutdown_rx.clone();
    // Looked for in whatever a hook writes or a Provider is sent.
    let git_secrets = Arc::new(crate::git_actions::Secrets::of_environment());
    let git_actions = git_actions::GitActions::new(git_actions::GitActionParts {
        pull_requests: pull_requests.clone(),
        source_control: source_control.clone(),
        sessions: sessions.clone(),
        copy: crate::git_actions::CopyWriter::new(
            errands,
            model_catalog.clone(),
            sessions.clone(),
            settings.subscribe(),
            source_control.clone(),
            {
                let operations = operations.clone();
                Arc::new(move || {
                    operations
                        .landing_selection()
                        .map(|selection| selection.provider)
                })
            },
            git_secrets.clone(),
        ),
        clock: timings.clock.clone(),
        hook_timeout: timings.git_hook_timeout,
        hook_grace: timings.git_hook_grace,
        secrets: git_secrets.clone(),
        // Where no Agent's sandbox lets it write, as a temporary directory
        // is open to most.
        apart: config.data_dir().join("pushes"),
        shutdown: git_action_shutdown,
    });
    sessions.start_supervision(
        timings.subagent_inactivity_second,
        provider_shutdown_rx.clone(),
    );
    let preview_network_policy: Arc<dyn crate::preview_browser::NetworkPolicyProbe> =
        match &timings.preview_network_policy {
            Some(probe) => Arc::clone(&probe.0),
            None => Arc::new(crate::preview_browser::SystemNetworkPolicyProbe::new()),
        };
    let (visual_preview_runner, preview_browser_manager): (
        Arc<dyn crate::visual_preview::VisualPreviewRunner>,
        Option<crate::preview_browser::PreviewBrowserManager>,
    ) = match (&timings.visual_preview_runner, &timings.preview_browser) {
        (Some(runner), injected_browser) => (
            Arc::clone(&runner.0),
            injected_browser.as_ref().map(|b| b.0.clone()),
        ),
        (None, Some(injected_browser)) => {
            let manager = injected_browser.0.clone();
            (
                Arc::new(crate::visual_preview::RealVisualPreviewRunner::new(
                    manager.clone(),
                )),
                Some(manager),
            )
        }
        (None, None) => {
            let manager = crate::preview_browser::PreviewBrowserManager::new(config.data_dir());
            (
                Arc::new(crate::visual_preview::RealVisualPreviewRunner::new(
                    manager.clone(),
                )),
                Some(manager),
            )
        }
    };
    let mut visual_previews = crate::visual_preview::VisualPreviewService::new(
        visual_preview_runner,
        timings.clock.clone(),
        timings.visual_preview,
    )
    .with_storage(repository.clone())
    .with_export_dir(config.data_dir().join("visual-exports"))
    .with_settings(settings.subscribe());
    if let Some(libraries) = timings.visual_libraries.clone() {
        visual_previews = visual_previews.with_library_catalog(libraries);
    }
    if let Some(browser_manager) = preview_browser_manager {
        visual_previews = visual_previews.with_browser_preparer(
            crate::visual_preview::PreviewBrowserPreparer::new(
                browser_manager,
                preview_network_policy,
                settings.subscribe(),
            ),
        );
    }
    sessions.set_visual_previews(visual_previews.clone());
    if !timings.visual_preview.sweep_interval.is_zero() {
        let sweep_previews = visual_previews.clone();
        let sweep_clock = timings.clock.clone();
        let sweep_interval = timings.visual_preview.sweep_interval;
        let mut sweep_shutdown = provider_shutdown_rx.clone();
        tokio::spawn(async move {
            let interval_ms = u64::try_from(sweep_interval.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            loop {
                let next = crate::protocol::SessionTimestamp(
                    sweep_clock.now().0.saturating_add(interval_ms),
                );
                tokio::select! {
                    () = crate::provider::wait_for_shutdown(&mut sweep_shutdown) => break,
                    () = sweep_clock.sleep_until(next) => {
                        sweep_previews.expire_abandoned();
                    }
                }
            }
        });
    }
    let broker_routes = broker::router(
        broker_access,
        BrokerTools::new(
            model_catalog.clone(),
            providers.clone(),
            sessions.clone(),
            operations.clone(),
            settings.subscribe(),
        )
        .with_wait_timings(broker::WaitTimings {
            second: timings.broker_wait_second,
            progress_every: timings.broker_wait_progress_interval,
        })
        .placing_calls_within(timings.broker_call_placed_within)
        .with_clock(timings.clock.clone())
        .with_visual_previews(visual_previews.clone())
        .with_visual_preview_progress_interval(timings.visual_preview_progress_interval)
        .with_forge(
            forge_standing,
            pull_requests.clone(),
            git_actions.clone(),
            issues.clone(),
        ),
        provider_shutdown_rx,
    );
    #[cfg(test)]
    let tested_operations = operations.clone();
    #[cfg(test)]
    let tested_pull_requests = pull_requests.clone();
    let updates = updates::UpdateService::new(
        timings.updates.clone(),
        updates::UpdateContext {
            data_dir: config.data_dir().to_owned(),
            state_base_dir: config.state_base_dir().to_owned(),
            data_base_dir: config.data_base_dir().to_owned(),
            config_dir: config.config_dir().map(Path::to_path_buf),
            identity_store: config.identity_store().map(|store| store.to_string()),
            channel: config.channel().to_owned(),
            instance_id: descriptor.identity.instance_id,
        },
        settings.subscribe(),
        update_shutdown,
    );
    updates.spawn();
    let wsl_env_binary = timings
        .wsl_env_binary
        .clone()
        .or_else(crate::wsl::WslService::env_binary_from_process);
    let wsl_service = crate::wsl::WslService::new(
        config.channel(),
        timings.pairing_protocol,
        timings.updates.clone(),
        wsl.clone(),
        serving.clone(),
        identity_admin.clone(),
        operations.clone(),
        settings.subscribe(),
        wsl_env_binary,
    );
    wsl_service.spawn_background(wsl_shutdown, updates.committed_self_update_on_start());
    pull_requests.follow_checkout_moves();
    pull_request_watches::ServerWatcher {
        forge: forge.clone(),
        sessions: sessions.clone(),
        providers: providers.clone(),
        source_control: source_control.clone(),
        settings: settings.subscribe(),
        clock: timings.clock.clone(),
        timings: timings.pull_request_watches,
    }
    .spawn(shutdown.provider_shutdown.subscribe());
    let interactive_pairing = match timings.interactive_pairing_hook.as_ref() {
        Some(hook) => crate::serving::pq_interactive::InteractivePairingBridge::from_hook(
            &hook.0,
            serving.subscribe_interactive_pairing(),
        ),
        None => crate::serving::pq_interactive::InteractivePairingBridge::live(
            serving.clone(),
            serving.subscribe_interactive_pairing(),
        ),
    };
    let initial_tailscale_enabled = settings.borrow().settings.network_map.tailscale;
    let state = AppState(Arc::new(ServerParts {
        remote_edits: Default::default(),
        channel: Arc::<str>::from(config.channel()),
        preparations,
        orphan_checks,
        source_control,
        // The paths this Server's clients name Workspaces by, its Sidekick
        // Workspace among them. The listing an Agent reads keeps the bare
        // discovery, naming that Workspace by the directory it can act on.
        workspace_paths: crate::paths::workspace_paths_from_home(config.home_dir().as_deref())
            .with_sidekick_workspace(&sidekick_workspace.directory()),
        current_dir: config.current_dir().ok(),
        descriptor: Arc::new(descriptor.clone()),
        sessions: sessions.clone(),
        providers: providers.clone(),
        operations,
        model_catalog,
        skill_catalog,
        landing_agent_selection,
        landing_memory: landing_memory.clone(),
        onboarded,
        tailscale: Arc::new(crate::tailscale::TailscaleObserver::with_ttl_and_clock(
            initial_tailscale_enabled,
            timings.tailscale_sample_ttl,
            Arc::new(std::time::Instant::now),
        )),
        settings,
        serving: serving.clone(),
        local_connectivity_epoch: (uuid::Uuid::new_v4().as_u128() as u64) | 1,
        local_connectivity_started_at: std::time::Instant::now(),
        local_connectivity_latest_revision: std::sync::atomic::AtomicU64::new(0),
        local_connectivity_cache: std::sync::Mutex::new(None),
        remote_topology_hub: network_topology::SharedRemoteTopologyHub::new(),
        topology_detail_refs: network_topology::TopologyDetailRefRegistry::new(),
        interactive_activity: watch::channel(0).0,
        interactive_pairing,
        wsl: wsl.clone(),
        wsl_service: wsl_service.clone(),
        relays: relays.clone(),
        identity: identity_admin.clone(),
        shutdown: shutdown.clone(),
        timings,
        storage: repository,
        attachments: attachment_store,
        sidekick_workspace,
        // One read of a path is outstanding at once whatever the limit, so
        // no more are than this Server knows Workspaces that never answer,
        // and one that does answer is never passed over for want of room.
        recent_workspace_reads: Arc::new(reads_apart::ReadsApart::new(
            "shaman-recent-workspace-read",
            usize::MAX,
        )),
        outlines_served: Arc::default(),
        invite_requests: Arc::default(),
        confirmations: Default::default(),
        cache_rates: crate::provider::HostedCacheRates::new(registry.clone()),
        updates,
        forge,
        issues,
        saved_views,
        pull_requests,
        git_actions: git_actions.clone(),
    }));
    tokio::spawn(landing_memory.follow_remotes());
    let invite_requests = state.invite_requests.clone();
    let outlines_served = state.outlines_served.clone();
    tokio::spawn(brokered::forget_gone_peers(
        state.clone(),
        state.serving.gone_peers(),
    ));
    tokio::spawn(brokered::hold_to_lowered_ceilings(
        state.clone(),
        state.serving.lowered_ceilings(),
    ));
    // When each Peer was last seen is stored every so often until the stop
    // begins, and once more as Serving ends.
    let (peers_seen, mut peers_stopping) =
        (serving.clone(), shutdown.provider_shutdown.subscribe());
    let peer_last_seen_flush_interval = state.timings.peer_last_seen_flush_interval;
    tokio::spawn(async move {
        tokio::select! {
            () = peers_seen.store_peers_seen_every(peer_last_seen_flush_interval) => {}
            () = wait_for_shutdown(&mut peers_stopping) => {}
        }
    });
    // Bounded shared passive Tailscale status collection independent of map
    // visibility and LAN discovery (`#1288`). Watches `networkMap.tailscale`
    // for immediate opt-out invalidation, runs server-level wake detection even
    // when `enable_lan_discovery == false`, and stops cleanly on shutdown.
    {
        let tailscale_bg = Arc::clone(&state.tailscale);
        let tailscale_for_wake = Arc::clone(&state.tailscale);
        serving.set_wake_invalidation_hook(Some(Arc::new(move || {
            tailscale_for_wake.invalidate_on_wake_or_roam();
        })));
        let provider = state
            .timings
            .tailscale_provider
            .as_ref()
            .map(|p| Arc::clone(&p.0));
        let route_inspector = state
            .timings
            .tailscale_route_inspector
            .as_ref()
            .map(|r| Arc::clone(&r.0));
        let refresh_interval = state
            .timings
            .tailscale_refresh_interval
            .max(Duration::from_millis(5));
        let wake_poll_interval = state
            .timings
            .tailscale_wake_poll_interval
            .max(Duration::from_millis(5));
        let wake_clock: Arc<dyn Fn() -> (std::time::SystemTime, std::time::Instant) + Send + Sync> =
            state
                .timings
                .tailscale_wake_clock
                .as_ref()
                .map(|c| Arc::clone(&c.0))
                .unwrap_or_else(|| {
                    Arc::new(|| (std::time::SystemTime::now(), std::time::Instant::now()))
                });
        let serving_for_live_ips = serving.clone();
        let live_socket_ips = move || -> std::collections::HashSet<std::net::IpAddr> {
            let mut ips = std::collections::HashSet::new();
            for entry in serving_for_live_ips
                .redeemer()
                .live_outgoing_connections_with_sockets()
            {
                if let Some(addr) = entry.remote_addr {
                    ips.insert(crate::tailscale::normalize_ip(addr.ip()));
                }
            }
            for entry in serving_for_live_ips.live_incoming_connections_with_sockets() {
                if let Some(addr) = entry.remote_addr {
                    ips.insert(crate::tailscale::normalize_ip(addr.ip()));
                }
            }
            ips
        };
        let mut settings_rx = state.settings.subscribe();
        let mut ts_stopping = shutdown.provider_shutdown.subscribe();
        if let Some(provider) = provider {
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(refresh_interval);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut wake_ticker = tokio::time::interval(wake_poll_interval);
                wake_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                wake_ticker.tick().await;
                let (mut last_wall, mut last_mono) = (wake_clock)();
                let wake_jump_threshold = Duration::from_secs(15);
                loop {
                    tokio::select! {
                        biased;
                        () = wait_for_shutdown(&mut ts_stopping) => break,
                        changed = settings_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            let enabled = settings_rx.borrow_and_update().settings.network_map.tailscale;
                            let was_enabled = tailscale_bg.is_enabled();
                            tailscale_bg.set_enabled(enabled);
                            if enabled && !was_enabled {
                                tailscale_bg
                                    .refresh_once(
                                        provider.as_ref(),
                                        route_inspector.as_deref(),
                                        &live_socket_ips,
                                    )
                                    .await;
                                ticker.reset();
                            }
                        }
                        _ = wake_ticker.tick() => {
                            let (now_wall, now_mono) = (wake_clock)();
                            let wall_delta = now_wall
                                .duration_since(last_wall)
                                .unwrap_or(Duration::ZERO);
                            let mono_delta = now_mono.saturating_duration_since(last_mono);
                            last_wall = now_wall;
                            last_mono = now_mono;
                            let jumped = wall_delta
                                > mono_delta.saturating_add(wake_jump_threshold)
                                || mono_delta
                                    > wake_poll_interval.saturating_add(wake_jump_threshold);
                            if jumped {
                                tailscale_bg.invalidate_on_wake_or_roam();
                            }
                        }
                        _ = ticker.tick() => {
                            if tailscale_bg.is_enabled() {
                                tailscale_bg
                                    .refresh_once(
                                        provider.as_ref(),
                                        route_inspector.as_deref(),
                                        &live_socket_ips,
                                    )
                                    .await;
                            }
                        }
                    }
                }
            });
        }
    }
    let (app, _) = served_routes(Some(&state)).into_parts();
    let app = app
        .layer(DefaultBodyLimit::max(COMMAND_BODY_LIMIT))
        .with_state(state)
        .merge(broker_routes);
    let descriptor_path = config.descriptor_path();
    let instance_id = descriptor.identity.instance_id;
    let task_lifecycle = lifecycle.clone();
    let task_shutdown = shutdown.clone();
    let providers_for_shutdown = providers.clone();
    let mut provider_shutdown_requested = task_shutdown.provider_shutdown.subscribe();
    let provider_shutdown_task = tokio::spawn(async move {
        wait_for_shutdown(&mut provider_shutdown_requested).await;
        providers_for_shutdown.shutdown().await;
    });
    let serving_as_it_stops = serving.clone();
    task_shutdown.on_stopping(Box::new(move |_| {
        serving_as_it_stops.stop_awaiting_requests();
    }));
    let serving_for_shutdown = serving.clone();
    let wsl_for_shutdown = wsl.clone();
    let relays_for_shutdown = relays.clone();
    let git_actions_for_shutdown = git_actions.clone();
    let git_commits_for_shutdown = git_actions;
    let providers_for_take_down = providers.clone();
    let connections = Arc::new(crate::serving::RevocableConnections::default());
    let listener = connections::LoopbackListener::new(listener, connections.clone());
    // A stop runs in two stages, and ends — the election let go — within
    // `shutdown_deadline` and `shutdown_overrun` of when it began, however
    // each step goes.
    //
    // First, until the deadline, it lets go gracefully of all it can
    // abandon: the local API drains the requests in flight once the stop's
    // record and grace are done; the connections to Relays end and the
    // Serving listener stops; and the Providers, told to stop as the stop
    // began, are waited on as they settle their Turns and take their process
    // trees down. Should the deadline come first, that is cut short: every
    // connection to the local API is cut, dropping whatever was in flight on
    // it, the Providers' process trees are killed, the connections to Relays
    // end, and the Serving listener is stopped as the overrun allows.
    //
    // Then, until the overrun runs out, come the steps never skipped: the
    // gate the Providers write through closes, what is held of the Subagents
    // on Remotes is written, storage is flushed, the
    // Manual stop's record is waited on, a commit a git action has made has
    // the Repository's index brought up to it, and the runtime descriptor is
    // removed where it still names this Server. Each is given up on once the
    // overrun runs out: storage keeps what had landed, whole, and the
    // record and the descriptor are left as they stand. Last the election
    // lock is let go — though never while a write of this Server's to the
    // Channel's state directory may still land (`election::Holding`).
    let task = tokio::spawn(async move {
        let provider_stop = provider_shutdown_task.abort_handle();
        let graceful = {
            let task_shutdown = task_shutdown.clone();
            let serving = serving_for_shutdown.clone();
            let wsl = wsl_for_shutdown.clone();
            let relays = relays_for_shutdown.clone();
            async move {
                let served = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = shutdown_rx.await;
                    })
                    .await
                    .context("serve local HTTP API");
                relays.shutdown();
                // Non-destructive WSL stop: drop only `wsl.exe` anchors and
                // Job Object; never send `Manual stop` into WSL2 (ADR-0104).
                wsl.shutdown().await;
                serving.shutdown().await;
                serving.redeemer().shutdown().await;
                task_shutdown.stop_providers();
                let providers_stopped = provider_shutdown_task
                    .await
                    .context("Provider shutdown task panicked");
                git_actions_for_shutdown.settle().await;
                // A Clone the requests just drained left landing, or
                // removing what it made, is seen through a while yet — once
                // every Clone run apart for a Peer, stopped as the stop
                // began, has let go of what it began.
                if tokio::time::timeout(clone_settle, async {
                    detached_clones.stopped().await;
                    clones_for_shutdown.settle_clones().await;
                })
                .await
                .is_err()
                {
                    tracing::warn!(
                        "a Clone was still landing as the server stopped; what it leaves is \
                         removed at the next start"
                    );
                }
                (served, providers_stopped)
            }
        };
        let graceful = task_shutdown.by_deadline(shutdown_deadline, graceful).await;
        // The stop has begun by now, whichever finished first.
        let overrun_ends = task_shutdown.stopping_since().unwrap_or_else(Instant::now)
            + shutdown_deadline
            + shutdown_overrun;
        let (result, provider_shutdown_result) = match graceful {
            Some(stopped) => stopped,
            None => {
                tracing::error!(
                    deadline = ?shutdown_deadline,
                    "the server's stop outlasted its deadline; cutting its connections and \
                     killing its Providers"
                );
                connections.revoke_all();
                provider_stop.abort();
                providers_for_take_down.take_down();
                relays_for_shutdown.shutdown();
                let stopped = async {
                    wsl_for_shutdown.shutdown().await;
                    serving_for_shutdown.shutdown().await;
                    serving_for_shutdown.redeemer().shutdown().await;
                };
                if tokio::time::timeout_at(overrun_ends, stopped)
                    .await
                    .is_err()
                {
                    tracing::warn!(
                        "the Serving listener did not stop before the stop's overrun ran out"
                    );
                }
                (
                    Err(anyhow::anyhow!(
                        "the server's stop outlasted its {shutdown_deadline:?} deadline and was \
                         cut short: requests still in flight were dropped and its Providers killed"
                    )),
                    Ok(()),
                )
            }
        };
        task_shutdown.stop_provider_updates();
        if tokio::time::timeout_at(overrun_ends, task_shutdown.provider_updates_drained())
            .await
            .is_err()
        {
            tracing::warn!(
                "a Provider update was still writing a Session when the stop overran; storage is \
                 flushed without waiting on it"
            );
        }
        // A Subagent whose record is lost is one its Remote runs for nobody.
        // It has half of what is left of the overrun, as everything the
        // Sessions hold is still to be flushed.
        driven_remote_subagents
            .finish(overrun_ends.saturating_duration_since(Instant::now()) / 2)
            .await;
        let storage_shutdown_result =
            match tokio::time::timeout_at(overrun_ends, storage_writer.shutdown()).await {
                Ok(flushed) => flushed.context("shut down storage writer"),
                Err(_) => Err(anyhow::anyhow!(
                    "storage was still being flushed when the server's stop overran; whatever \
                     had not landed by then may be lost"
                )),
            };
        task_shutdown.settle_stop_record(overrun_ends).await;
        if tokio::time::timeout_at(overrun_ends, git_commits_for_shutdown.commits_settled())
            .await
            .is_err()
        {
            tracing::warn!(
                "a commit was still being made as the server's stop overran; run `git reset` in \
                 its worktree if its changes read as though they were undone"
            );
        }
        if let Err(error) = &result {
            tracing::error!("server task failed: {error:#}");
            task_lifecycle.send_replace(LifecycleState::Failed);
        }
        // The task's own hold on the election goes to the removal, the
        // last write it makes, so the election is let go as that is done.
        remove_own_descriptor(descriptor_path, instance_id, overrun_ends, holding).await;
        result
            .and(provider_shutdown_result)
            .and(storage_shutdown_result)
    });
    lifecycle.send_if_modified(|state| {
        if *state == LifecycleState::Starting {
            *state = LifecycleState::Ready;
            true
        } else {
            false
        }
    });
    election::watch(
        standing_lock,
        config.descriptor_path(),
        instance_id,
        state_dir_check_interval,
        shutdown.clone(),
        shutdown.provider_shutdown.subscribe(),
    );
    relays.start();
    identity_admin.start();
    tracing::info!(
        %address,
        instance_id = %descriptor.identity.instance_id,
        pid = descriptor.identity.pid,
        channel = config.channel(),
        "Shaman server ready"
    );

    Ok(RunningServer {
        descriptor,
        session_events: SessionEventSink {
            sessions,
            lifecycle: lifecycle.subscribe(),
        },
        shutdown,
        serving,
        wsl,
        workspace_discovery: workspace_discovery_rx,
        workspace_reads: WorkspaceReads {
            discovery: root_discovery,
            standing: registry_standing,
        },
        outlines_served,
        invite_requests,
        visual_previews,
        task,
        #[cfg(test)]
        operations: tested_operations,
        #[cfg(test)]
        pull_requests: tested_pull_requests,
    })
}

async fn list_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.model_catalog.list().await).into_response()
}

async fn refresh_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.model_catalog.refresh().await).into_response()
}

/// What a client connecting says to a server that may so far serve only what
/// it remembered: ask each Provider this process has not yet heard from. The
/// answer arrives on the events stream as each discovery settles, so this
/// returns as soon as the asking has begun.
async fn warm_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state.model_catalog.warm();
    StatusCode::ACCEPTED.into_response()
}

async fn list_skills(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<SkillCatalogRequest>(
        &state,
        request,
        "Skill Catalog listing",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.skill_catalog.list(request).await {
        Ok(catalog) => Json(catalog).into_response(),
        Err(error) => skill_catalog_error_response(error),
    }
}

async fn refresh_skills(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<SkillCatalogRequest>(
        &state,
        request,
        "Skill Catalog refresh",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.skill_catalog.refresh(request).await {
        Ok(catalog) => Json(catalog).into_response(),
        Err(error) => skill_catalog_error_response(error),
    }
}

async fn events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };

    let app = headers
        .get(crate::protocol::APP_EVENTS_HEADER)
        .is_some_and(|value| value == "1")
        .then(|| state.serving.redeemer().open_app(state.relays.subscribe()));
    let run = state.descriptor.identity.instance_id;
    let mut sequence = 0_u64;
    Sse::new(
        event_stream(
            shutdown,
            state.settings.subscribe(),
            state.model_catalog.clone(),
            state.relays.subscribe(),
            ServingEvents {
                stretch: state.serving.serving(),
                listener: state.serving.listener(),
                invite_listeners: InviteListeners {
                    udp: state.serving.subscribe_udp_listening(),
                    advertise: state.serving.subscribe_advertise_direct_quic(),
                    host: state.serving.wsl_listener(),
                },
                direct_addresses: state.serving.subscribe_direct_addresses(),
                interactive: state.interactive_activity.subscribe(),
                invite: state.serving.invite_standing(),
                work: state.sessions.inbound_work(),
                offers: state.serving.offers(),
                remotes: state.serving.redeemer().clone(),
                peers: state.serving.peer_listing(),
                identity: state.identity.standing(),
            },
            state.landing_memory.current(),
            OnboardingAndUpdates {
                onboarded: state.onboarded.subscribe(),
                updates: state.updates.subscribe(),
                wsl: state.wsl_service.subscribe(),
            },
        )
        .map(move |event| {
            let _keep_alive = &app;
            // The connected comment is first. Keepalive comments are
            // added outside this stream and never advance its sequence.
            let index = sequence;
            sequence += 1;
            event.map(|item| {
                if index == 0 {
                    item
                } else {
                    item.id(format!("{run}/{index}"))
                }
            })
        }),
    )
    .keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(state.timings.sse_keepalive_interval)
            .text("keep-alive"),
    )
    .into_response()
}

struct InviteListeners {
    udp: watch::Receiver<crate::serving::UdpListenerState>,
    advertise: watch::Receiver<bool>,
    host: watch::Receiver<crate::serving::WslListenerState>,
}
impl InviteListeners {
    fn snapshot(
        &self,
        direct: &crate::serving::direct_addresses::DirectAddressSnapshot,
    ) -> crate::protocol::InviteSources {
        use crate::serving::direct_addresses::DirectAddressSnapshot as Scan;
        crate::protocol::InviteSources {
            addresses: direct.active_direct_addresses(),
            scan_overflow: matches!(
                direct,
                Scan::OpenUnavailable {
                    reason: crate::serving::DirectScanFailure::Overflow { .. },
                    ..
                } | Scan::Open {
                    last_error: Some(crate::serving::DirectScanFailure::Overflow { .. }),
                    ..
                }
            ),
            scan_error: match direct {
                Scan::OpenUnavailable { reason, .. }
                | Scan::Open {
                    last_error: Some(reason),
                    ..
                } => Some(reason.to_string()),
                _ => None,
            },
            udp: self
                .udp
                .borrow()
                .open()
                .filter(|_| *self.advertise.borrow())
                .map(|u| crate::protocol::InviteUdp {
                    address: u.address,
                    dual_stack: u.dual_stack,
                }),
            wsl_port: match self.host.borrow().open_way() {
                Some(crate::protocol::Way::Wsl { port }) => Some(port),
                _ => None,
            },
        }
    }
    async fn changed(
        &mut self,
        direct: &mut watch::Receiver<crate::serving::direct_addresses::DirectAddressSnapshot>,
    ) -> Result<(), watch::error::RecvError> {
        tokio::select! {
            r = self.udp.changed() => r,
            r = self.advertise.changed() => r,
            r = self.host.changed() => r,
            r = direct.changed() => r,
        }
    }
}
/// What the event stream tells a Client of how Serving stands.
struct ServingEvents {
    stretch: watch::Receiver<crate::serving::ServingStretch>,
    listener: watch::Receiver<ListenerState>,
    invite_listeners: InviteListeners,
    direct_addresses: watch::Receiver<crate::serving::direct_addresses::DirectAddressSnapshot>,
    interactive: watch::Receiver<u32>,
    invite: watch::Receiver<crate::protocol::InviteStanding>,
    work: watch::Receiver<Vec<crate::protocol::InboundWork>>,
    offers: watch::Receiver<crate::protocol::PairBackOffers>,
    /// The Remotes this Server is paired with, which its Clients are told of
    /// as they stand and then as each changes.
    remotes: crate::pairing::Redeemer,
    /// The Peers it has enrolled, told likewise.
    peers: crate::serving::PeerListing,
    /// How this Server's identity key stands.
    identity: watch::Receiver<crate::protocol::IdentityStanding>,
}

/// What the event stream tells a Client of whether the Server was onboarded,
/// how its updater stands, and how its WSL2 service stands.
struct OnboardingAndUpdates {
    onboarded: watch::Receiver<bool>,
    /// How its updater stands, told as it changes and never as the stream
    /// opens: a Client reads it once from `GET /v1/update`.
    updates: watch::Receiver<crate::protocol::update::UpdateSnapshot>,
    /// How the Windows WSL2 service stands, told as it changes and never as
    /// the stream opens: a Client reads it once from `GET /v1/wsl`.
    wsl: watch::Receiver<crate::protocol::wsl::WslSnapshot>,
}

struct EventStreamState {
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    settings: watch::Receiver<SettingsSnapshot>,
    model_catalog: ModelCatalogService,
    catalog_changes: watch::Receiver<u64>,
    /// The catalog this stream last pushed, so a change that leaves the
    /// catalog as the client already has it is not pushed again.
    pushed_catalog: ModelCatalog,
    relays: watch::Receiver<RelayListing>,
    stretch: watch::Receiver<crate::serving::ServingStretch>,
    listener: watch::Receiver<ListenerState>,
    invite_listeners: InviteListeners,
    direct_addresses: watch::Receiver<crate::serving::direct_addresses::DirectAddressSnapshot>,
    pushed_direct_addresses: crate::protocol::InviteSources,
    interactive: watch::Receiver<u32>,
    invite: watch::Receiver<crate::protocol::InviteStanding>,
    work: watch::Receiver<Vec<crate::protocol::InboundWork>>,
    offers: watch::Receiver<crate::protocol::PairBackOffers>,
    onboarded: watch::Receiver<bool>,
    remotes: crate::pairing::Redeemer,
    remote_changes: watch::Receiver<u64>,
    /// The Remotes this stream last pushed, so a change that leaves what a
    /// Client is told as it already has it is not pushed again.
    pushed_remotes: Vec<crate::protocol::Remote>,
    peers: crate::serving::PeerListing,
    peer_changes: watch::Receiver<u64>,
    /// The Peers this stream last pushed, as [`peers_as_news`] has them.
    pushed_peers: Vec<Peer>,
    /// The Server's own key as the stream last told it: told as soon as the
    /// Server has made it, and again whenever replacing the identity makes
    /// another.
    told_own_key: Option<String>,
    identity: watch::Receiver<crate::protocol::IdentityStanding>,
    /// How the updater stands, told as it changes and never as the stream
    /// opens: a Client reads it once from `GET /v1/update`.
    updates: watch::Receiver<crate::protocol::update::UpdateSnapshot>,
    /// How the Windows WSL2 service stands, told as it changes and never as
    /// the stream opens: a Client reads it once from `GET /v1/wsl`.
    wsl: watch::Receiver<crate::protocol::wsl::WslSnapshot>,

    finished: bool,
}

fn relays_event(listing: &RelayListing) -> Event {
    Event::default()
        .event(RELAYS_EVENT)
        .json_data(listing.public_progress())
        .expect("Relay listings always serialize")
}

fn interactive_event(active: u32) -> Event {
    Event::default()
        .event(crate::protocol::interactive_pairing::INTERACTIVE_BUSY_EVENT)
        .json_data(active != 0)
        .expect("a boolean serializes")
}

fn invite_standing_event(standing: &crate::protocol::InviteStanding) -> Event {
    Event::default()
        .event(crate::protocol::INVITE_STANDING_EVENT)
        .json_data(standing)
        .expect("how an Invite stands always serializes")
}

fn offers_event(
    offers: &crate::protocol::PairBackOffers,
    work: &[crate::protocol::InboundWork],
) -> Event {
    let mut offers = offers.clone();
    offers.work = work.to_vec();
    Event::default()
        .event(crate::protocol::PAIR_BACK_EVENT)
        .json_data(offers)
        .expect("offers to pair back always serialize")
}

fn remotes_event(remotes: &[crate::protocol::Remote]) -> Event {
    Event::default()
        .event(crate::protocol::REMOTES_EVENT)
        .json_data(remotes)
        .expect("Remote listings always serialize")
}

fn landing_memory_event(memory: &LandingMemory) -> Event {
    Event::default()
        .event(LANDING_MEMORY_EVENT)
        .json_data(memory)
        .expect("what the Landing remembers was stored as JSON")
}

fn peers_event(peers: &[Peer]) -> Event {
    Event::default()
        .event(crate::protocol::PEERS_EVENT)
        .json_data(peers)
        .expect("Peer listings always serialize")
}

/// `peers` but for when each was last seen, which moves with whatever a Peer
/// asks and is no news of it.
fn peers_as_news(mut peers: Vec<Peer>) -> Vec<Peer> {
    for peer in &mut peers {
        peer.last_seen_at = None;
    }
    peers
}

fn own_key_event(fingerprint: &str) -> Event {
    Event::default()
        .event(crate::protocol::OWN_KEY_EVENT)
        .json_data(fingerprint)
        .expect("a key fingerprint always serializes")
}

fn onboarded_event(onboarded: bool) -> Event {
    Event::default()
        .event(ONBOARDED_EVENT)
        .json_data(onboarded)
        .expect("whether the Server has been onboarded always serializes")
}

fn identity_standing_event(standing: &crate::protocol::IdentityStanding) -> Event {
    Event::default()
        .event(crate::protocol::IDENTITY_STANDING_EVENT)
        .json_data(standing)
        .expect("how an identity key stands always serializes")
}

fn serving_listener_event(state: &ListenerState, running: bool) -> Event {
    Event::default()
        .event(SERVING_LISTENER_EVENT)
        .json_data(crate::protocol::ServingListener {
            listener: state.clone(),
            running,
        })
        .expect("listener states always serialize")
}

fn serving_direct_addresses_event(addresses: &crate::protocol::InviteSources) -> Event {
    Event::default()
        .event(SERVING_DIRECT_ADDRESSES_EVENT)
        .json_data(addresses)
        .expect("direct addresses always serialize")
}

fn event_stream(
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    mut settings: watch::Receiver<SettingsSnapshot>,
    model_catalog: ModelCatalogService,
    mut relays: watch::Receiver<RelayListing>,
    ServingEvents {
        mut stretch,
        mut listener,
        invite_listeners,
        mut direct_addresses,
        mut interactive,
        mut invite,
        mut work,
        mut offers,
        remotes,
        peers,
        mut identity,
    }: ServingEvents,
    landing_memory: LandingMemory,
    OnboardingAndUpdates {
        mut onboarded,
        mut updates,
        mut wsl,
    }: OnboardingAndUpdates,
) -> impl futures_util::Stream<Item = std::result::Result<Event, std::convert::Infallible>> {
    // Every connecting client receives the effective-settings snapshot before
    // any other protocol event; later replacements re-push through the watch.
    let snapshot = settings_snapshot_event(&settings.borrow_and_update());
    // The Model Catalog as the server holds it follows the Settings snapshot;
    // the change watch is read first so an answer landing between here and
    // the snapshot is pushed rather than lost.
    let mut catalog_changes = model_catalog.subscribe();
    catalog_changes.mark_unchanged();
    let pushed_catalog = model_catalog.current();
    let catalog = model_catalog_event(&pushed_catalog);
    // The Server's Relays as they stand follow, and then each revision of
    // them: this is the Server's own stream, refused to Peers, so its Relays
    // reach its Clients and nobody else.
    let listing = relays_event(&relays.borrow_and_update());
    // How the Serving listener stands comes next, followed by its current live
    // direct addresses, and then each change of either, so a Client offers
    // this machine's addresses only while it listens and detects stale invites
    // even across disconnects.
    let listening = serving_listener_event(
        &listener.borrow_and_update(),
        stretch.borrow_and_update().serving,
    );
    let pushed_direct_addresses = invite_listeners.snapshot(&direct_addresses.borrow_and_update());
    let initial_direct_addresses = serving_direct_addresses_event(&pushed_direct_addresses);
    // Empty readings replace anything a previous attachment held.
    let invite_standing = invite_standing_event(&invite.borrow_and_update());
    let offering = offers_event(&offers.borrow_and_update(), &work.borrow_and_update());
    let busy = interactive_event(*interactive.borrow_and_update());
    // Whether the Server has been onboarded comes last, and then each change
    // of it. A Client read it in its health before the stream opened, so
    // another Client may have marked the Server between the two: what the
    // stream says is what holds.
    let onboarding = onboarded_event(*onboarded.borrow_and_update());
    // The fingerprint of its own key follows, where it has made one: what
    // another Server names it by, so a Client reading that Server's tree
    // knows a Session there is on its own Server. A Server makes its key
    // when it first Serves, redeems an Invite or logs in at a Relay, each of
    // which this stream tells of: where it has none yet, the stream tells
    // its key on the turn after it is made, as it does a key that replacing
    // the identity makes in place of the last.
    let told_own_key = remotes.own_fingerprint().ok();
    let own_key = told_own_key.as_deref().map(own_key_event);
    // The Remotes it is paired with follow, and then each change of them,
    // so a Remote gained, renamed or removed by any Client or command shows
    // in every Client at once. The change watch is read first, so a change
    // landing between here and the listing is pushed rather than lost.
    let mut remote_changes = remotes.listing_changes();
    remote_changes.mark_unchanged();
    let pushed_remotes = remotes.committed_remotes();
    let remote_listing = remotes_event(&pushed_remotes);
    // What was last chosen on the Landing follows the Remotes it may name, and
    // is never told again: a choice made in one Client moves no other's
    // Landing.
    let landing_memory = landing_memory_event(&landing_memory);
    // The Peers it has enrolled follow, and then each change of them, read the
    // same way: so one enrolled, removed, edited, or come or gone by whatever
    // did it shows in every Client at once.
    let mut peer_changes = peers.changes();
    peer_changes.mark_unchanged();
    let listed_peers = peers.list();
    let peer_listing = peers_event(&listed_peers);
    let pushed_peers = peers_as_news(listed_peers);
    // How its identity key stands comes last, and then each change of it:
    // read from its data directory as the Server keeps it, never by asking
    // any store or hardware for the key.
    let identity_standing = identity_standing_event(&identity.borrow_and_update());
    let first = stream::once(async move {
        Ok::<_, std::convert::Infallible>(Event::default().comment("connected"))
    })
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(snapshot)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(catalog)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(listing)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(listening)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(initial_direct_addresses)
    }))
    .chain(stream::iter([Ok(invite_standing), Ok(offering), Ok(busy)]))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(onboarding)
    }))
    .chain(stream::iter(own_key.map(Ok::<_, std::convert::Infallible>)))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(remote_listing)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(landing_memory)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(peer_listing)
    }))
    .chain(stream::once(async move {
        Ok::<_, std::convert::Infallible>(identity_standing)
    }));
    let state = EventStreamState {
        shutdown,
        settings,
        model_catalog,
        catalog_changes,
        pushed_catalog,
        relays,
        stretch,
        listener,
        invite_listeners,
        direct_addresses,
        pushed_direct_addresses,
        interactive,
        invite,
        work,
        offers,
        onboarded,
        remotes,
        remote_changes,
        pushed_remotes,
        peers,
        peer_changes,
        pushed_peers,
        told_own_key,
        identity,
        updates: {
            updates.mark_unchanged();
            updates
        },
        wsl: {
            wsl.mark_unchanged();
            wsl
        },
        finished: false,
    };
    let updates = stream::unfold(state, |mut state| async move {
        if state.finished {
            return None;
        }
        if let Ok(fingerprint) = state.remotes.own_fingerprint()
            && state.told_own_key.as_ref() != Some(&fingerprint)
        {
            let event = own_key_event(&fingerprint);
            state.told_own_key = Some(fingerprint);
            return Some((Ok::<_, std::convert::Infallible>(event), state));
        }
        loop {
            tokio::select! {
                biased;
                changed = state.shutdown.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let shutdown = state.shutdown.borrow_and_update().clone()?;
                    let event = Event::default()
                        .event(SERVER_SHUTDOWN_EVENT)
                        .json_data(shutdown)
                        .expect("server shutdown intents always serialize");
                    state.finished = true;
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.settings.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = settings_snapshot_event(&state.settings.borrow_and_update());
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.catalog_changes.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    // A change that leaves the catalog as this client already
                    // has it — a discovery settling on the very Models it was
                    // shown mid-refresh — is not worth a push.
                    let catalog = state.model_catalog.current();
                    if catalog == state.pushed_catalog {
                        continue;
                    }
                    let event = model_catalog_event(&catalog);
                    state.pushed_catalog = catalog;
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.relays.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = relays_event(&state.relays.borrow_and_update());
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.work.changed(), if state.work.has_changed().is_ok() => {
                    if changed.is_ok(){
                        let event=offers_event(&state.offers.borrow(),&state.work.borrow_and_update());
                        return Some((Ok(event),state));
                    }
                }
                changed = state.offers.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = offers_event(&state.offers.borrow_and_update(),&state.work.borrow());
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.interactive.changed(), if state.interactive.has_changed().is_ok() => {
                    if changed.is_ok() {
                        let event = interactive_event(*state.interactive.borrow_and_update());
                        return Some((Ok(event), state));
                    }
                }
                changed = state.invite.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = invite_standing_event(&state.invite.borrow_and_update());
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                Ok(()) = state.stretch.changed() => {
                    let event = serving_listener_event(&state.listener.borrow_and_update(), state.stretch.borrow_and_update().serving);
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.listener.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = serving_listener_event(&state.listener.borrow_and_update(), state.stretch.borrow_and_update().serving);
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.invite_listeners.changed(&mut state.direct_addresses) => {
                    if changed.is_err() {
                        return None;
                    }
                    let addresses = state.invite_listeners.snapshot(&state.direct_addresses.borrow_and_update());
                    if addresses == state.pushed_direct_addresses {
                        continue;
                    }
                    state.pushed_direct_addresses = addresses.clone();
                    return Some((
                        Ok::<_, std::convert::Infallible>(serving_direct_addresses_event(&addresses)),
                        state,
                    ));
                }
                changed = state.onboarded.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = onboarded_event(*state.onboarded.borrow_and_update());
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.remote_changes.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let remotes = state.remotes.committed_remotes();
                    if remotes == state.pushed_remotes {
                        continue;
                    }
                    let event = remotes_event(&remotes);
                    state.pushed_remotes = remotes;
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.peer_changes.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let peers = state.peers.list();
                    let news = peers_as_news(peers.clone());
                    if news == state.pushed_peers {
                        continue;
                    }
                    state.pushed_peers = news;
                    return Some((Ok::<_, std::convert::Infallible>(peers_event(&peers)), state));
                }
                changed = state.identity.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = identity_standing_event(&state.identity.borrow_and_update());
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.updates.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = Event::default()
                        .event(crate::protocol::update::UPDATE_STATUS_EVENT)
                        .json_data(&*state.updates.borrow_and_update())
                        .expect("how the updater stands always serializes");
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
                changed = state.wsl.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let event = Event::default()
                        .event(crate::protocol::wsl::WSL_STATUS_EVENT)
                        .json_data(&*state.wsl.borrow_and_update())
                        .expect("WSL snapshot always serializes");
                    return Some((Ok::<_, std::convert::Infallible>(event), state));
                }
            }
        }
    });

    first.chain(updates)
}

/// The one way a client changes a Setting: the very operation a Sidekick's
/// `set_setting` performs (see [`SessionOperations::change_setting`]), whose
/// refreshed snapshot reaches every attached client — the mutating one
/// included, which also reads it back as this command's answer.
async fn mutate_setting(State(state): State<AppState>, request: Request) -> Response {
    let mutation = match decode_session_command::<SettingMutation>(
        &state,
        request,
        "Setting mutation",
    )
    .await
    {
        Ok(mutation) => mutation,
        Err(response) => return response,
    };
    let is_serving_change = matches!(mutation, SettingMutation::ServingEnabled { .. });
    match state.operations.change_setting(mutation).await {
        Ok(SettingChanged {
            snapshot,
            serving: None,
        }) => {
            if is_serving_change {
                state.wsl.notify_watcher();
            }
            Json(snapshot).into_response()
        }
        Ok(SettingChanged {
            serving: Some(not_adopted),
            ..
        }) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::ServingListenerFailed,
            not_adopted.detail(),
        ),
        Err(error) => settings_mutation_response(&error),
    }
}

/// Why a change of a Setting never landed, as every route making one answers.
fn settings_mutation_response(error: &SettingsMutationError) -> Response {
    let (status, code) = settings_mutation_status(error);
    session_error_response(status, code, error.to_string())
}

/// The status and code every route answers `error` with.
fn settings_mutation_status(error: &SettingsMutationError) -> (StatusCode, SessionErrorCode) {
    match error {
        SettingsMutationError::NoConfigRoot => (
            StatusCode::CONFLICT,
            SessionErrorCode::ConfigRootUnavailable,
        ),
        SettingsMutationError::NotEditable { .. } => (
            StatusCode::CONFLICT,
            SessionErrorCode::ConfigDocumentNotEditable,
        ),
        SettingsMutationError::Io { .. } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            SessionErrorCode::ConfigDocumentWriteFailed,
        ),
        SettingsMutationError::Refused { .. } => {
            (StatusCode::BAD_REQUEST, SessionErrorCode::InvalidCommand)
        }
        // A Session on the Provider needs to be idle, as a deletion of it would.
        SettingsMutationError::ProviderWorking { .. } => {
            (StatusCode::CONFLICT, SessionErrorCode::WorkingSession)
        }
    }
}

async fn issue_invite(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<IssueInviteRequest>(
        &state,
        request,
        "Invite issuance",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.serving.issue_invite(request).await {
        Ok(invite) => Json(invite).into_response(),
        Err(error) => own_pairing_error_response(&state, error),
    }
}

async fn preview_invite(State(state): State<AppState>, request: Request) -> Response {
    state
        .invite_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let request = match decode_session_command::<crate::protocol::PreviewInviteRequest>(
        &state,
        request,
        "Invite preview",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.serving.preview_invite(&request.invite) {
        Ok(preview) => Json(preview).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

async fn verify_invite(State(state): State<AppState>, request: Request) -> Response {
    state
        .invite_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let request = match decode_session_command::<crate::protocol::PrepareInviteRequest>(
        &state,
        request,
        "Verify machine",
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return e,
    };
    match state.serving.redeemer().verify_invite(request).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => own_pairing_error_response(&state, e),
    }
}
async fn release_invite(State(state): State<AppState>, request: Request) -> Response {
    let reference =
        match decode_session_command::<Uuid>(&state, request, "Cancel invite review").await {
            Ok(v) => v,
            Err(e) => return e,
        };
    let released = state.serving.redeemer().release_invite(reference);
    state
        .invite_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Json(released).into_response()
}

async fn redeem_review(State(state): State<AppState>, request: Request) -> Response {
    let crate::protocol::ConfirmInviteReview { reference, request } =
        match decode_session_command::<crate::protocol::ConfirmInviteReview>(
            &state,
            request,
            "Confirm invite review",
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return e,
        };
    // Claim synchronously so dropping the client's review lease can no
    // longer release work we have accepted.
    let work = match state.serving.redeemer().accept_review(reference, request) {
        Ok(work) => work,
        Err(error) => return own_pairing_error_response(&state, error),
    };
    // No await between recording acceptance and detaching the worker.
    let (tx, rx) = tokio::sync::watch::channel(None);
    {
        let mut operations = state.confirmations.lock().unwrap();
        // Keep pending work and retryable saves. Only settled outcomes
        // can be evicted, oldest first.
        if operations.len() >= 512 {
            let Some(position) = operations.iter().position(|(_, rx)| {
                matches!(
                    &*rx.borrow(),
                    Some(Ok(crate::protocol::InviteCompletion::Saved(_)) | Err(_))
                )
            }) else {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            };
            operations.remove(position);
        }
        operations.push_back((reference, rx));
    }
    tokio::spawn(async move {
        tx.send_replace(Some(work.await));
    });
    Json(true).into_response()
}

type Confirmation = tokio::sync::watch::Receiver<
    Option<Result<crate::protocol::InviteCompletion, crate::pairing::PairingFailure>>,
>;

async fn confirmation_status(State(state): State<AppState>, request: Request) -> Response {
    read_confirmation(state, request, false).await
}
async fn save_confirmation(State(state): State<AppState>, request: Request) -> Response {
    read_confirmation(state, request, true).await
}
async fn read_confirmation(state: AppState, request: Request, save: bool) -> Response {
    use crate::protocol::InviteCompletion;
    let id = match decode_session_command::<Uuid>(&state, request, "Pairing result").await {
        Ok(id) => id,
        Err(e) => return e,
    };
    let Some(mut result) = state
        .confirmations
        .lock()
        .unwrap()
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, rx)| rx.clone())
    else {
        return session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::InvalidCommand,
            "This pairing attempt is no longer pending. Verify the machine again.",
        );
    };
    let Ok(answer) = result.wait_for(Option::is_some).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if !save && state.serving.lose_status_reply() {
        return StatusCode::OK.into_response();
    }
    match answer.clone().unwrap() {
        Ok(InviteCompletion::RetrySaving(remote)) if save => {
            let outcome = match state.serving.redeemer().save_confirmed_remote(&remote) {
                Ok(()) => Ok(InviteCompletion::Saved(remote)),
                Err(e) if e.code == SessionErrorCode::RemoteNameConflict => Err(e),
                Err(_) => return Json(InviteCompletion::RetrySaving(remote)).into_response(),
            };
            if let Some((_, rx)) = state
                .confirmations
                .lock()
                .unwrap()
                .iter_mut()
                .find(|(key, _)| *key == id)
            {
                *rx = tokio::sync::watch::channel(Some(outcome.clone())).1;
            }
            match outcome {
                Ok(done) => Json(done).into_response(),
                Err(e) => own_pairing_error_response(&state, e),
            }
        }
        Ok(done) => Json(done).into_response(),
        Err(e) => own_pairing_error_response(&state, e),
    }
}

async fn redeem_invite(State(state): State<AppState>, request: Request) -> Response {
    state
        .invite_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let request =
        match decode_session_command::<RedeemInviteRequest>(&state, request, "Invite redemption")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.serving.redeemer().redeem_invite(request).await {
        Ok(remote) => Json(remote).into_response(),
        Err(error) => own_pairing_error_response(&state, error),
    }
}

async fn list_peers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json::<Vec<Peer>>(state.serving.list_peers()).into_response()
}

/// Changes what one of this Server's Peers may do here, its Pairing standing.
async fn update_peer(
    State(state): State<AppState>,
    AxumPath(peer_id): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<crate::protocol::UpdatePeerRequest>(
        &state,
        request,
        "Peer update",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.serving.update_peer(&peer_id, &request) {
        Ok(peer) => Json(peer).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

async fn set_peer_network_sharing(
    State(state): State<AppState>,
    AxumPath(peer_id): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<crate::protocol::SetNetworkSharingRequest>(
        &state,
        request,
        "Peer network sharing",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .serving
        .set_peer_network_sharing(&peer_id, request.share)
    {
        Ok(peer) => Json(peer).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

async fn set_remote_network_sharing(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<crate::protocol::SetNetworkSharingRequest>(
        &state,
        request,
        "Remote network sharing",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .serving
        .redeemer()
        .set_remote_network_sharing(&name, request.share)
    {
        Ok(remote) => Json(remote).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// Answers, with nothing to say, once the Remote `name`, having refused a
/// Client what it asked for, is worth asking again: kept in view until then
/// for that Client, which asks nothing of the Remote meanwhile (ADR-0106).
async fn await_allowed_at_remote(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<crate::protocol::AwaitAllowedQuery>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut stopping = state.shutdown.provider_shutdown.subscribe();
    tokio::select! {
        () = state.serving.redeemer().allowed_again(&name, query.wanted) => {}
        () = wait_for_shutdown(&mut stopping) => {}
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn list_remotes(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json::<Vec<Remote>>(state.serving.redeemer().committed_remotes()).into_response()
}

async fn probe_remote(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<ProbeRemoteQuery>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if query.diagnostic {
        return match state.serving.redeemer().check_connectivity(&name).await {
            Ok(health) => Json(health).into_response(),
            Err(error) => pairing_error_response(error),
        };
    }
    let demand = if query.wake {
        crate::wsl::WakeDemand::ExplicitUser
    } else {
        crate::wsl::WakeDemand::Passive
    };
    if let Err(error) = state.wsl.ensure_remote_ready(&name, demand).await {
        if error.key_mismatch {
            // A recreated WSL distro presenting a wrong pin fails wake fast
            // with key-mismatch guidance, but never marks the paired Remote
            // revoked; only an authenticated revocation reports `Revoked`.
            return Json(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: None,
                host: None,
                wrong_pin: true,
            })
            .into_response();
        }
        return match error.code {
            SessionErrorCode::PairingAuthenticationFailed => Json(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Revoked,
                unreachable: None,
                host: None,
                wrong_pin: false,
            })
            .into_response(),
            SessionErrorCode::PairingConnectionFailed => Json(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: error.unreachable,
                host: None,
                wrong_pin: false,
            })
            .into_response(),
            _ => pairing_error_response(error.into_pairing_failure()),
        };
    }
    match state.serving.redeemer().probe_remote(&name).await {
        Ok(health) => Json(health).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// Classifies a proxied Client request beneath `/v1/remotes/{name}` as either
/// passive background streaming/listing (suppressed after `wsl --shutdown` or
/// `Manual stop`) or targeted user demand (a Landing move, opening/prompting a
/// Session, etc., which wakes `ExternallyStopped` distros, ADR-0104).
fn proxy_wake_demand(method: &axum::http::Method, path: &str) -> crate::wsl::WakeDemand {
    let is_sse_stream = path == "/v1/session-events"
        || path == "/v1/events"
        || (path.starts_with("/v1/sessions/")
            && (path.ends_with("/events") || path.ends_with("/subagent-tree/events")));
    let is_background_listing = *method == axum::http::Method::GET && path == "/v1/sessions";
    if is_sse_stream || is_background_listing {
        crate::wsl::WakeDemand::Passive
    } else {
        crate::wsl::WakeDemand::Targeted
    }
}

async fn proxy_remote(
    State(state): State<AppState>,
    AxumPath((name, _path)): AxumPath<(String, String)>,
    mut request: Request,
) -> Response {
    // The Serving listener carries no Peer's request here; one it vouches for
    // is refused all the same, so this Server's Remotes are its own Clients'
    // alone to reach whatever the listener lets through (ADR-0105).
    match brokered::asking_peer(&state, request.headers()) {
        Ok(None) => {}
        Ok(Some(_)) => return StatusCode::FORBIDDEN.into_response(),
        Err(refusal) => return refusal,
    }
    let Some(path_and_query) = request
        .uri()
        .path_and_query()
        .map(axum::http::uri::PathAndQuery::as_str)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((_, remote_path_and_query)) = path_and_query
        .strip_prefix("/v1/remotes/")
        .and_then(|path| path.split_once('/'))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(uri): std::result::Result<axum::http::Uri, _> =
        format!("/{remote_path_and_query}").parse()
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // A Client's act on a Remote is the user's own, and names no author.
    if request.headers().contains_key(AUTHOR_HEADER) {
        return client_author_refusal();
    }
    let demand = proxy_wake_demand(request.method(), uri.path());
    if let Err(error) = state.wsl.ensure_remote_ready(&name, demand).await {
        return pairing_error_response(error.into_pairing_failure());
    }
    *request.uri_mut() = uri;
    match crate::serving::proxy_remote(state.serving.redeemer(), &name, request, None).await {
        Ok(response) => response,
        Err(error) => pairing_error_response(error),
    }
}

/// Renames one of the Remotes this Server is paired with, keeping its
/// Pairing; every Client of this Server hears it on its event stream.
async fn rename_remote(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<crate::protocol::RenameRemoteRequest>(
        &state,
        request,
        "Remote rename",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match apply_remote_edit(&state, &name, &request.name, None) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => pairing_error_response(error),
    }
}

async fn remote_edit(State(state): State<AppState>, request: Request) -> Response {
    use crate::protocol::RemoteEditRequest::{self, Apply, Lookup};
    let query =
        match decode_session_command::<RemoteEditRequest>(&state, request, "Remote edit").await {
            Ok(query) => query,
            Err(response) => return response,
        };
    let id = match &query {
        Apply(edit) => edit.id,
        Lookup(id) => *id,
    };
    // Local edits are synchronous. A lookup racing a commit waits for its receipt.
    let mut receipts = state.remote_edits.lock().expect("remote edits");
    let result = if let Some((prior, result)) = receipts.iter().find(|(e, _)| e.id == id) {
        Some(if matches!(&query,Apply(edit) if edit!=prior) {
            Err("Operation already used".to_owned())
        } else {
            result.clone()
        })
    } else if let Apply(edit) = query {
        let result = if edit
            .icon
            .as_deref()
            .is_some_and(|icon| shaman_icons::glyph(icon).is_none())
        {
            Err("Choose an icon from the catalog.".to_owned())
        } else {
            apply_remote_edit(&state, &edit.reviewed_name, &edit.name, Some(&edit))
                .map_err(|failure| failure.message)
        };
        if receipts.len() >= 256 {
            receipts.pop_front();
        }
        receipts.push_back((edit, result.clone()));
        Some(result)
    } else {
        None
    };
    Json(result).into_response()
}

fn apply_remote_edit(
    state: &AppState,
    name: &str,
    new_name: &str,
    edit: Option<&crate::protocol::RemoteEdit>,
) -> Result<(), crate::pairing::PairingFailure> {
    // A concurrent discovery must see the listing and the distribution record
    // on the same side of the rename.
    state.wsl_service.with_stable_listing(|| {
        state
            .serving
            .redeemer()
            .edit_remote_before_notify(name, new_name, edit, || {
                if let Err(error) = state.wsl.on_remote_renamed(name, new_name) {
                    tracing::warn!(
                        old = %name,
                        new = %new_name,
                        "could not update WSL distro record after remote rename: {error:#}"
                    );
                }
                state.sessions.rename_remote(name, new_name);
            })
    })?;
    if name != new_name {
        state.operations.finish_rename_remote(name, new_name);
    }
    Ok(())
}

/// Sets the Icon the user chose for one of this Server's Remotes, refused
/// where the Icon Catalog carries no such Icon or no Remote has that name. It
/// is this Server's own record that changes, so the Remote itself is never
/// asked, and an unreachable Remote takes an Icon as readily as one that
/// answers.
async fn set_remote_icon(
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<SetRemoteIconRequest>(
        &state,
        request,
        "Remote Icon",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if shaman_icons::glyph(&request.icon).is_none() {
        return pairing_error_response(crate::pairing::PairingFailure::new(
            SessionErrorCode::InvalidIcon,
            format!("`{}` is not an Icon Catalog name", request.icon),
        ));
    }
    match state
        .serving
        .redeemer()
        .set_remote_icon(&name, &request.icon)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => pairing_error_response(error),
    }
}

async fn end_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(serial): AxumPath<u64>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if state.serving.end_invite(serial) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::CONFLICT.into_response()
    }
}

#[derive(serde::Deserialize)]
struct RemoteReview {
    fingerprint: Option<String>,
}

async fn remove_remote(
    Query(review): Query<RemoteReview>,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Non-destructive disconnect (ADR-0104): withdraw Peer record on WSL2 if
    // currently reachable (without waking a stopped distro), delete Windows's
    // Pairing record, then terminate only the `wsl.exe` anchor and delete
    // Windows's channel-local WSL distro record while preserving the Linux
    // binary, Sessions/DB, identity key, WSL listener state, and reverse
    // `WSL2 -> Windows` Pairing.
    // Once accepted, finish withdrawal and local cleanup even if the client closes.
    let outcome = tokio::spawn(async move {
        let pin = review.fingerprint.as_deref();
        let result = if state.wsl.records().by_remote(&name).is_some() {
            state.wsl_service.remove_reviewed_distro(&name, pin).await
        } else {
            state
                .serving
                .redeemer()
                .remove_reviewed_remote(&name, pin)
                .await
        };
        match result {
            Ok(removal) => Json(removal).into_response(),
            Err(error) => pairing_error_response(error),
        }
    })
    .await;
    outcome.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(serde::Deserialize)]
struct PeerReview {
    paired_at: Option<u64>,
}

async fn remove_peer(
    Query(review): Query<PeerReview>,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(peer_id): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state
        .serving
        .remove_reviewed_peer(&peer_id, review.paired_at)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// Removes every Peer at once, and whatever Invite stands.
async fn remove_every_peer(
    State(state): State<AppState>,
    headers: HeaderMap,
    review: Option<Json<crate::protocol::InboundReview>>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = state.sessions.with_inbound_work(|work| {
        let mut review = review.map(|r| r.0);
        if let Some(expected) = &mut review
            && std::mem::take(&mut expected.offers.work) != work
        {
            return Err(crate::pairing::PairingFailure::new(
                crate::protocol::SessionErrorCode::PeerNotFound,
                "Delegated work changed. Review access again.",
            ));
        }
        state.serving.remove_reviewed_peers(review.as_ref())
    });
    match result {
        Ok(removed) => Json(removed).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// The offers to pair back this Server holds and has made, as it tells its
/// Clients of them.
async fn list_offers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut offers = state.serving.offers().borrow().clone();
    offers.work = state.sessions.with_inbound_work(std::convert::identity);
    Json(offers).into_response()
}

/// This Server's user answers an offer a Peer made it.
async fn answer_offer(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<Uuid>,
    request: Request,
) -> Response {
    let answer = match decode_session_command::<crate::protocol::AnswerOfferRequest>(
        &state,
        request,
        "Offer answer",
    )
    .await
    {
        Ok(answer) => answer,
        Err(response) => return response,
    };
    match state.serving.answer_offer(id, answer) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// Gives the Client asking the Notice of an offer, where none has had it.
async fn claim_offer_notice(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<Uuid>,
    request: Request,
) -> Response {
    let claim = match decode_session_command::<crate::protocol::OfferNoticeClaim>(
        &state,
        request,
        "Offer Notice claim",
    )
    .await
    {
        Ok(claim) => claim,
        Err(response) => return response,
    };
    match state.serving.claim_offer_notice(id, claim.claimant) {
        Ok(claimed) => Json(crate::protocol::OfferNoticeClaimed { claimed }).into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// This Server's user withdraws an offer it made a Remote.
async fn withdraw_offer(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<Uuid>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.serving.withdraw_offer(id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => pairing_error_response(error),
    }
}

/// `error` answered to one of this Server's own Clients, on a route refused
/// to Peers: where the identity key is lost for good, with what starting
/// again with a new identity would end, which no Peer is ever told.
fn own_pairing_error_response(
    state: &AppState,
    mut error: crate::pairing::PairingFailure,
) -> Response {
    error.identity_problem = error
        .identity_problem
        .map(|problem| state.identity.for_own_clients(problem));
    pairing_error_response(error)
}

fn pairing_error_response(error: crate::pairing::PairingFailure) -> Response {
    let status = crate::serving::failure_status(&error);
    error_response(
        status,
        SessionError {
            unreachable: error.unreachable,
            identity_problem: error.identity_problem,
            ..SessionError::new(error.code, error.message)
        },
    )
}

fn model_catalog_event(catalog: &ModelCatalog) -> Event {
    Event::default()
        .event(MODEL_CATALOG_EVENT)
        .json_data(catalog)
        .expect("Model Catalogs always serialize")
}

fn settings_snapshot_event(snapshot: &SettingsSnapshot) -> Event {
    Event::default()
        .event(SETTINGS_SNAPSHOT_EVENT)
        .json_data(snapshot)
        .expect("settings snapshots always serialize")
}

async fn session_catalog_events(
    State(state): State<AppState>,
    Query(query): Query<crate::protocol::SessionCatalogQuery>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let reads = match reads_forge(&state, &headers) {
        Ok(reads) => reads,
        Err(response) => return response,
    };
    let events = session_catalog_event_stream(
        reads,
        state
            .sessions
            .subscribe_catalog(state.workspace_paths.clone()),
        state.skill_catalog.subscribe(),
        state.model_catalog.clone(),
        state.operations.clone(),
        shutdown,
        state.timings.sse_keepalive_interval,
    );
    // Capture the remembered catalog before asking Providers. Warming through
    // the subscription keeps a Remote on one transport connection and never
    // waits for discovery before delivering the snapshot.
    if query.warm_models {
        state.model_catalog.warm();
    }
    Sse::new(events).into_response()
}

struct SessionCatalogEventStreamState {
    keepalive: tokio::time::Interval,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    sessions: broadcast::Receiver<crate::protocol::SessionCatalogUpdate>,
    skills: broadcast::Receiver<SkillCatalog>,
    delivered_revision: SessionCatalogRevision,
    models: ModelCatalogService,
    model_changes: watch::Receiver<u64>,
    pushed_models: ModelCatalog,
    operations: SessionOperations,
    /// Whether its reader may be told what GitHub holds ([`reads_forge`]).
    reads_forge: bool,
    workspace_changes: operations::WorkspaceListingChanges,
    /// The revision of the Workspace listing this stream last pushed, so a
    /// change that leaves the listing at it is not pushed again.
    pushed_workspaces: WorkspaceListingRevision,
}

fn workspace_listing_event(listing: &WorkspaceListing) -> Event {
    Event::default()
        .event(WORKSPACE_LISTING_EVENT)
        .json_data(listing)
        .expect("Workspace listings always serialize")
}

/// The Session catalog as a client follows it: its snapshot, then each
/// change; the Model Catalog and the Workspace listing as they stand, then
/// each that moves them (ADR 0052); and each Skill Catalog discovered. A
/// Peer follows it too, through the Pairing, so all of it reaches a
/// Remote's Clients alike.
fn session_catalog_event_stream(
    reads_forge: bool,
    feed: SessionCatalogFeed,
    skills: broadcast::Receiver<SkillCatalog>,
    models: ModelCatalogService,
    operations: SessionOperations,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive_interval: Duration,
) -> impl futures_util::Stream<Item = std::result::Result<Event, std::convert::Infallible>> {
    let revision = feed.snapshot.revision;
    let snapshot = Event::default()
        .event(SESSION_CATALOG_SNAPSHOT_EVENT)
        .id(revision.event_id())
        .json_data(feed.snapshot)
        .expect("Session catalog snapshots always serialize");
    // Subscribe before reading the snapshot so a discovery completing during
    // connection setup cannot be missed.
    let mut model_changes = models.subscribe();
    model_changes.mark_unchanged();
    let pushed_models = models.current();
    let model_snapshot = model_catalog_event(&pushed_models);
    // The Workspace listing follows, its changes heard of from before it is
    // read, so none landing meanwhile is lost.
    let workspace_changes = operations.workspace_listing_changes();
    let listing = operations.workspace_listing_now();
    let pushed_workspaces = listing.revision;
    let workspace_snapshot = workspace_listing_event(&listing);
    let state = SessionCatalogEventStreamState {
        keepalive: tokio::time::interval_at(
            Instant::now() + keepalive_interval,
            keepalive_interval,
        ),
        shutdown,
        sessions: feed.updates,
        skills,
        delivered_revision: revision,
        models,
        model_changes,
        pushed_models,
        operations,
        reads_forge,
        workspace_changes,
        pushed_workspaces,
    };
    let updates = stream::unfold(state, |mut state| async move {
        if state.shutdown.borrow().is_some() {
            return None;
        }
        loop {
            let event = tokio::select! {
                biased;
                changed = state.shutdown.changed() => {
                    let _ = changed;
                    return None;
                }
                received = state.sessions.recv() => {
                    let update = match received {
                        Ok(update) => update,
                        Err(broadcast::error::RecvError::Closed | broadcast::error::RecvError::Lagged(_)) => return None,
                    };
                    if !update.revision.immediately_follows(state.delivered_revision) {
                        return None;
                    }
                    state.delivered_revision = update.revision;
                    let update = if state.reads_forge {
                        update
                    } else {
                        crate::protocol::SessionCatalogUpdate {
                            change: update.change.without_forge(),
                            ..update
                        }
                    };
                    Event::default()
                        .event(SESSION_CATALOG_UPDATED_EVENT)
                        .id(update.revision.event_id())
                        .json_data(update)
                        .expect("Session catalog updates always serialize")
                }
                received = state.skills.recv() => {
                    match received {
                        Ok(catalog) => Event::default()
                            .event(SKILL_CATALOG_UPDATED_EVENT)
                            .json_data(catalog)
                            .expect("Skill Catalog updates always serialize"),
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "client Skill Catalog event stream lagged");
                            Event::default().comment("skill-catalog-updates-lagged")
                        }
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
                changed = state.model_changes.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    let catalog = state.models.current();
                    if catalog == state.pushed_models {
                        continue;
                    }
                    let event = model_catalog_event(&catalog);
                    state.pushed_models = catalog;
                    event
                }
                changed = state.workspace_changes.changed() => {
                    if changed.is_err() {
                        return None;
                    }
                    // A move that leaves the listing as this client already
                    // has it — a reading finding what the last one did, a
                    // Description set as it stood — is not worth a push.
                    let listing = state.operations.workspace_listing_now();
                    if listing.revision == state.pushed_workspaces {
                        continue;
                    }
                    state.pushed_workspaces = listing.revision;
                    workspace_listing_event(&listing)
                }
                _ = state.keepalive.tick() => Event::default().comment("keep-alive"),
            };
            return Some((Ok::<_, std::convert::Infallible>(event), state));
        }
    });
    stream::once(async move { Ok(snapshot) })
        .chain(stream::once(async move { Ok(model_snapshot) }))
        .chain(stream::once(async move { Ok(workspace_snapshot) }))
        .chain(updates)
}

impl Routes<AppState> {
    /// These routes, each bringing the Session a request names into memory
    /// before it is answered, where there is a `state` to bring it into.
    fn with_hydration(self, state: Option<&AppState>) -> Self {
        match state {
            Some(state) => self.route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                hydrate_session_request,
            )),
            None => self,
        }
    }
}

/// Every route this Server's own API serves, the Broker's aside, as
/// [`served_routes`] lists them.
#[cfg(test)]
pub(crate) fn served_api_routes() -> &'static [crate::route_table::Served] {
    static SERVED: std::sync::LazyLock<Vec<crate::route_table::Served>> =
        std::sync::LazyLock::new(|| served_routes(None).into_parts().1);
    &SERVED
}

/// Every route this Server's own API serves, its administration among them,
/// short of the Broker's, and no other: this table is the one way a route is
/// added to it, so the routes a Peer may ask are exactly those it lists.
/// Under `state` each Session route brings the Session a request names into
/// memory first; without it, the routes are only listed.
fn served_routes(state: Option<&AppState>) -> Routes<AppState> {
    Routes::new()
        .get("/health", health)
        .get("/v1/events", events)
        .get("/v1/session-events", session_catalog_events)
        .post("/v1/settings", mutate_setting)
        .post("/v1/pairing/invites", issue_invite)
        .delete("/v1/pairing/invites/{serial}", end_invite)
        .post("/v1/pairing/invites/preview", preview_invite)
        .post("/v1/pairing/invites/verify", verify_invite)
        .post("/v1/pairing/invites/confirm", redeem_review)
        .post("/v1/pairing/invites/status", confirmation_status)
        .post("/v1/pairing/invites/save", save_confirmation)
        .post("/v1/pairing/invites/release", release_invite)
        .get("/v1/pairing/remotes", list_remotes)
        .post("/v1/pairing/remotes", redeem_invite)
        .post("/v1/pairing/remotes/{name}/health", probe_remote)
        .get(
            "/v1/pairing/remotes/{name}/await-allowed",
            await_allowed_at_remote,
        )
        .post("/v1/pairing/remotes/{name}/icon", set_remote_icon)
        .post("/v1/pairing/remote-edit", remote_edit)
        .post("/v1/pairing/remotes/{name}/name", rename_remote)
        .put(
            "/v1/pairing/remotes/{name}/network-sharing",
            set_remote_network_sharing,
        )
        .delete("/v1/pairing/remotes/{name}", remove_remote)
        .any("/v1/remotes/{name}/{*path}", proxy_remote)
        .get("/v1/pairing/offers", list_offers)
        .delete("/v1/pairing/offers/{id}", withdraw_offer)
        .post("/v1/pairing/offers/{id}/answer", answer_offer)
        .post("/v1/pairing/offers/{id}/notice", claim_offer_notice)
        .get("/v1/pairing/peers", list_peers)
        .delete("/v1/pairing/peers", remove_every_peer)
        .patch("/v1/pairing/peers/{peer_id}", update_peer)
        .put(
            "/v1/pairing/peers/{peer_id}/network-sharing",
            set_peer_network_sharing,
        )
        .delete("/v1/pairing/peers/{peer_id}", remove_peer)
        .get("/v1/models", list_models)
        .post("/v1/models/refresh", refresh_models)
        .post("/v1/models/warm", warm_models)
        .post(
            crate::protocol::COMPOSER_REFERENCES_PATH,
            references::search,
        )
        .post("/v1/skills", list_skills)
        .post("/v1/skills/refresh", refresh_skills)
        .put(
            "/v1/landing-agent-selection",
            confirm_landing_agent_selection,
        )
        .put(LANDING_MEMORY_PATH, landing_memory::remember_landing_choice)
        .put("/v1/onboarded", mark_onboarded)
        .get("/v1/workspaces", list_workspaces)
        .post("/v1/workspaces/resolve", resolve_workspace)
        .get("/v1/workspaces/directory", list_directory)
        .post("/v1/workspaces/icon", set_workspace_icon)
        .post("/v1/workspaces/description", set_workspace_description)
        .post("/v1/workspaces/clone", clone_workspace)
        .post("/v1/workspaces/sidekick", resolve_sidekick_workspace)
        .post("/v1/workspaces/recent", resolve_recent_workspace)
        .post("/v1/checkouts/prepare", prepare_checkout)
        .post("/v1/checkouts/removal-preview", preview_checkout_removal)
        .post("/v1/checkouts/remove", remove_checkout)
        .post("/v1/attachments", attachments::upload_attachment)
        .get(
            "/v1/attachments/{attachment_id}",
            attachments::fetch_attachment,
        )
        .head(
            "/v1/attachments/{attachment_id}",
            attachments::head_attachment,
        )
        .get("/v1/sessions", list_sessions)
        .post("/v1/sessions", create_session)
        .post(
            crate::protocol::BROKERED_SUBAGENTS_PATH,
            brokered::spawn_brokered_subagent,
        )
        .post("/v1/usage-metrics", read_usage_metrics)
        .post("/v1/usage-metrics/insights", read_insights)
        .merge(
            Routes::new()
                .get("/v1/sessions/{session_id}", read_session)
                .delete("/v1/sessions/{session_id}", delete_session)
                .get(
                    "/v1/sessions/{session_id}/with-summary",
                    read_session_with_summary,
                )
                .get(
                    "/v1/sessions/{session_id}/outline",
                    read_session_tree_outline,
                )
                .get(SESSION_READING_PATH, read_session_reading)
                .post(
                    "/v1/sessions/{session_id}/agent-selection",
                    update_agent_selection,
                )
                .post(
                    "/v1/sessions/{session_id}/approval-posture",
                    update_approval_posture,
                )
                .post("/v1/sessions/{session_id}/settlement", settle_session)
                .post("/v1/sessions/{session_id}/icon", set_session_icon)
                .post("/v1/sessions/{session_id}/title", set_session_title)
                .post("/v1/sessions/{session_id}/move", move_session)
                .get(
                    "/v1/sessions/{session_id}/title/proposal",
                    title_proposal_offer,
                )
                .post(
                    "/v1/sessions/{session_id}/title/proposal",
                    propose_session_title,
                )
                .post("/v1/sessions/{session_id}/viewed", view_session)
                .post("/v1/sessions/{session_id}/prompts", admit_prompt)
                .post(
                    "/v1/sessions/{session_id}/prompts/{prompt_id}/promote",
                    promote_prompt,
                )
                .post(
                    "/v1/sessions/{session_id}/prompts/{prompt_id}/cancel",
                    cancel_prompt,
                )
                .post(
                    "/v1/sessions/{session_id}/questionnaires/{id}",
                    submit_questionnaire,
                )
                .post(
                    "/v1/sessions/{session_id}/approvals/{id}/decision",
                    submit_decision,
                )
                .post("/v1/sessions/{session_id}/interrupt", interrupt_session)
                .post("/v1/sessions/{session_id}/compact", compact_session)
                .get("/v1/sessions/{session_id}/context", context_breakdown)
                .get(FILE_CHANGE_DIFFS_PATH, file_change_diffs)
                .get(
                    crate::protocol::SESSION_VISUAL_PATH,
                    visuals::fetch_visual_summary,
                )
                .get(
                    crate::protocol::SESSION_VISUAL_STILL_PATH,
                    visuals::fetch_visual_still,
                )
                .get(
                    crate::protocol::SESSION_VISUAL_DOCUMENT_PATH,
                    visuals::fetch_visual_document,
                )
                .get(
                    crate::protocol::SESSION_VISUAL_ASSET_PATH,
                    visuals::fetch_visual_asset,
                )
                .get(
                    crate::protocol::SESSION_VISUAL_EXPORT_PATH,
                    visuals::fetch_visual_export,
                )
                .get(
                    crate::protocol::BROKERED_READING_PATH,
                    brokered::read_brokered_subagent,
                )
                .post(
                    crate::protocol::BROKERED_DELEGATIONS_PATH,
                    brokered::send_brokered_delegation,
                )
                .put(
                    crate::protocol::REMOTE_PARENT_POSTURE_PATH,
                    brokered::update_remote_parent_posture,
                )
                .get(
                    crate::protocol::BROKERED_EVENTS_PATH,
                    brokered::brokered_subagent_events,
                )
                .merge(pull_requests::session_routes())
                .get("/v1/sessions/{session_id}/events", session_events)
                .get(
                    "/v1/sessions/{session_id}/subagent-tree",
                    subagent_tree_events,
                )
                .with_hydration(state),
        )
        .post("/v1/server/stop", stop_server)
        .merge(updates::routes())
        .merge(relays::routes())
        .merge(identity::routes())
        .merge(providers::routes())
        .merge(serve::routes())
        .merge(network_topology::routes())
        .merge(interactive_pairing::routes())
        .merge(wsl::routes())
        .merge(forge::routes())
        .merge(issues::routes())
        .merge(pull_requests::routes())
        .merge(git_actions::routes())
}

async fn health(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    Json(
        state
            .descriptor
            .health(state.shutdown.lifecycle())
            .with_workspace_paths(state.workspace_paths.clone())
            .with_landing_agent_selection(state.landing_agent_selection.current())
            .with_new_session_agent_selection(state.operations.landing_selection())
            .with_onboarded(state.onboarded.current()),
    )
    .into_response()
}

/// Marks this Server onboarded, as a Client does once its reader finishes
/// Onboarding or leaves it; every attached Client hears so on its lifecycle
/// stream.
async fn mark_onboarded(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state.onboarded.mark();
    StatusCode::NO_CONTENT.into_response()
}

async fn confirm_landing_agent_selection(
    State(state): State<AppState>,
    request: Request,
) -> Response {
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let selection = match decode_session_command::<AgentSelection>(
        &state,
        request,
        "Landing Agent Selection update",
    )
    .await
    {
        Ok(selection) => selection,
        Err(response) => return response,
    };
    let selection = match normalize_agent_selection(
        &state,
        selection,
        landing_agent_selection_provider_conflict_response,
    ) {
        Ok(selection) => selection,
        Err(response) => return *response,
    };
    // A Session naming no Agent begins under it where the user here has chosen
    // none this Server offers, so a Peer leaves no Mode there that it could
    // not have chosen itself (ADR-0107).
    if let Some(peer) = &peer
        && let Err(past) = state.sessions.refuse_mode_past_ceiling(PeerSelection {
            peer,
            names_mode: state.operations.names_mode(&selection),
        })
    {
        return past_ceiling_response(past);
    }
    state.landing_agent_selection.confirm(selection.clone());
    Json(selection).into_response()
}

fn preparation_error(error: impl Into<String>) -> Response {
    session_error_response(
        StatusCode::UNPROCESSABLE_ENTITY,
        SessionErrorCode::InvalidWorkspace,
        error,
    )
}

async fn prepare_checkout(State(state): State<AppState>, request: Request) -> Response {
    use crate::protocol::PrepareCheckoutRequest;
    if let Some(refused) = users_act_refused(&state, request.headers()) {
        return refused;
    }
    let request = match decode_session_command::<PrepareCheckoutRequest>(
        &state,
        request,
        "Worktree preparation",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.operations.prepare_worktree(request).await {
        Ok(result) => Json(result).into_response(),
        Err(refusal) => preparation_error(refusal.to_string()),
    }
}

async fn removal_preview(
    state: &AppState,
    target: crate::protocol::CheckoutRemovalTarget,
) -> Result<crate::protocol::CheckoutRemovalPreview, String> {
    let inspection = state.source_control.inspect_removal(&target).await?;
    let branch_outcome = state
        .source_control
        .removal_branch_outcome(&target, &inspection)
        .await?;
    let activity = state.sessions.checkout_activity(&target.checkout);
    Ok(crate::protocol::CheckoutRemovalPreview {
        target,
        inspection,
        branch_outcome,
        affected_sessions: activity.affected,
        working_sessions: activity.working,
        pending_moves: activity.pending_moves,
    })
}
async fn preview_checkout_removal(State(state): State<AppState>, request: Request) -> Response {
    let target = match decode_session_command::<crate::protocol::CheckoutRemovalTarget>(
        &state,
        request,
        "Worktree removal preview",
    )
    .await
    {
        Ok(target) => target,
        Err(response) => return response,
    };
    let _guard = state
        .source_control
        .mutation_guard(&target.repository.id)
        .await;
    match removal_preview(&state, target).await {
        Ok(preview) => Json(preview).into_response(),
        Err(e) => preparation_error(e),
    }
}
async fn remove_checkout(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<crate::protocol::RemoveCheckoutRequest>(
        &state,
        request,
        "Worktree removal",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    // Preparation and admission take these locks in this order. Removal joins
    // that order so no intent can be recreated while its Worktree disappears.
    let _preparation_serial = state.preparations.serial.lock().await;
    let _guard = state
        .source_control
        .mutation_guard(&request.preview.target.repository.id)
        .await;
    let mut preview = match removal_preview(&state, request.preview.target.clone()).await {
        Ok(preview) => preview,
        Err(e) => return preparation_error(e),
    };
    let result = async {
        if preview.working_sessions != 0 { return Err("A Session associated with this Worktree is Working on this Server; force cannot override it".to_owned()); }
        if preview.pending_moves != 0 { return Err("A pending Move is bound for this Worktree; replace or cancel it first, as force cannot override it".to_owned()); }
        if preview != request.preview { return Err("Worktree conditions or affected Sessions changed; review the updated preview and confirm again".to_owned()); }
        if preview.inspection.requires_force() && !request.force { return Err("Git requires explicit force removal for these conditions; review and choose Force remove".to_owned()); }
        let preparations = state.preparations.for_destination(&preview.target.checkout.root)?;
        let recovery = crate::source_control::recovery_for_branch_outcome(
            &preview.inspection.checkout,
            preview.branch_outcome,
        )?;
        state.sessions.record_checkout(recovery.clone()).map_err(|e| format!("Cannot persist recovery facts before removal: {e}"))?;
        if state
            .sessions
            .checkout_activity(&preview.target.checkout)
            .blocks_removal()
        {
            return Err("A Session became Working or bound here; Worktree removal is blocked".into());
        }
        let branch_outcome = match state.source_control.remove_checkout(&preview.target, &preview.inspection, request.force, preview.branch_outcome).await {
            Ok(outcome) => outcome,
            Err(error) => {
                // The Worktree remains usable when Git refuses its removal.
                // Undo the provisional detached facts before reporting failure.
                state.sessions.record_checkout(preview.inspection.checkout.clone()).map_err(|restore| format!("{error}; cannot restore recovery facts after failed removal: {restore}"))?;
                return Err(error);
            }
        };
        // Checkout observation does not take the mutation guard and may have
        // published a branch reading while removal was in flight. Reassert the
        // recovery shape matching the actual branch outcome before Unavailable.
        let final_recovery = crate::source_control::recovery_for_branch_outcome(
            &preview.inspection.checkout,
            branch_outcome,
        )?;
        state.sessions.record_checkout(final_recovery).map_err(|e| format!("Cannot persist final recovery facts after removal: {e}"))?;
        for preparation in preparations {
            if let Err(retire) = state.preparations.retire(preparation.id) {
                let deleted = state.preparations.finish_retirement(preparation.id);
                if let Err(delete) = deleted {
                    tracing::warn!(
                        checkout = %preview.target.checkout.root.display(),
                        preparation = %preparation.id.0,
                        "Removed Worktree preparation could not be retired: {retire}; {delete}"
                    );
                }
                continue;
            }
            if let Err(error) = state
                .source_control
                .checkpoint(
                    crate::source_control::PreparationCheckpoint::IntentRetired,
                    &preparation,
                )
                .await
            {
                tracing::warn!(
                    preparation = %preparation.id.0,
                    "Retired Worktree preparation cleanup interrupted: {error}"
                );
                continue;
            }
            if let Err(error) = state.preparations.finish_retirement(preparation.id) {
                tracing::warn!(
                    preparation = %preparation.id.0,
                    "Retired Worktree preparation cleanup will retry after restart: {error}"
                );
            }
        }
        state.sessions.record_checkout(crate::protocol::CheckoutSummary { association: preview.target.checkout.clone(), revision: None, availability: crate::protocol::SourceControlAvailability::Unavailable { reason: "Worktree was explicitly removed; prompt a retained Session to recover it".into() } }).map_err(|e| e.to_string())?;
        Ok::<_, String>(branch_outcome)
    }.await;
    let (removed, error) = match result {
        Ok(branch_outcome) => {
            preview.branch_outcome = branch_outcome;
            (true, None)
        }
        Err(error) => (false, Some(error)),
    };
    Json(crate::protocol::RemoveCheckoutResult {
        preview,
        removed,
        error,
    })
    .into_response()
}

async fn create_session(State(state): State<AppState>, request: Request) -> Response {
    if let Some(refused) = users_act_refused(&state, request.headers()) {
        return refused;
    }
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let headers = request.headers().clone();
    let may_read = match reads_forge(&state, request.headers()) {
        Ok(allowed) => allowed,
        Err(response) => return response,
    };
    let mut request =
        match decode_posture_command::<CreateSessionRequest>(&state, request, "Session creation")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    // A Session begun from issues, or on a pull request, reads each of them
    // with this Server's sign-in as it is made, which a Peer may only where it
    // reads GitHub here (ADR-0114).
    if (!request.linked_issues.is_empty() || !request.linked_pull_requests.is_empty())
        && let Err(refused) = brokered::refuse_peer_lacking(
            &state,
            &headers,
            crate::protocol::PeerCapability::ForgeRead,
        )
    {
        return refused;
    }
    if let Some(response) = references::prepare(&state, &mut request.prompt, may_read).await {
        return response;
    }
    match state
        .operations
        .begin_session(request, peer.as_deref())
        .await
    {
        Ok(StoreOutcome::Created(snapshot)) => (
            StatusCode::CREATED,
            Json(if may_read {
                snapshot
            } else {
                snapshot.without_forge()
            }),
        )
            .into_response(),
        Ok(StoreOutcome::Existing(snapshot)) => (
            StatusCode::OK,
            Json(if may_read {
                snapshot
            } else {
                snapshot.without_forge()
            }),
        )
            .into_response(),
        Err(refusal) => prompt_refusal_response(&state, refusal),
    }
}

async fn update_approval_posture(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let request = match decode_posture_command::<UpdateApprovalPostureRequest>(
        &state,
        request,
        "Approval Posture update",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request
        .posture
        .as_ref()
        .is_some_and(|posture| !posture.is_known())
    {
        return too_old_for_this();
    }
    let settings = state.settings.borrow().settings.clone();
    match state.sessions.apply_approval_posture_command(
        session_id,
        request,
        &settings,
        peer.as_deref(),
    ) {
        Ok(mutation) => {
            // The brokered Subagents beneath the Session hold what was just
            // derived from this posture, each owed it on an actor of its own;
            // they are told alongside it, so the answer finds the tree
            // following the change.
            let own = async {
                match mutation.update {
                    Some(update) => state.providers.update_approval_posture(update).await,
                    None => Ok(crate::provider::ProviderPostureApplication::Applied),
                }
            };
            let (applied, ()) = tokio::join!(
                own,
                apply_live_posture_updates(&state.providers, mutation.derived)
            );
            match applied {
                Ok(_) => Json(
                    state
                        .sessions
                        .snapshot(session_id)
                        .and_then(|snapshot| snapshot.session.approval_posture)
                        .unwrap_or(mutation.posture),
                )
                .into_response(),
                Err(error) => session_error_response(
                    StatusCode::CONFLICT,
                    SessionErrorCode::InvalidCommand,
                    error,
                ),
            }
        }
        Err(ApprovalPostureMutationError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(ApprovalPostureMutationError::ProviderUnavailable) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::InvalidCommand,
            "Session has no Provider Approval Posture",
        ),
        Err(ApprovalPostureMutationError::ProviderConflict) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::InvalidCommand,
            "Approval Posture belongs to another Provider",
        ),
        Err(ApprovalPostureMutationError::InheritedByParent) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::InvalidCommand,
            "Subagent Approval Posture is inherited from its parent Session",
        ),
        Err(ApprovalPostureMutationError::PastCeiling(past)) => past_ceiling_response(past),
        Err(ApprovalPostureMutationError::Storage) => {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn apply_live_posture_updates(
    providers: &ProviderOrchestrator,
    changed: Vec<crate::sessions::ApprovalPostureUpdate>,
) {
    let updates = changed.into_iter().map(|update| async move {
        let session_id = update.session_id;
        if let Err(error) = providers.update_approval_posture(update).await {
            tracing::error!(session = %session_id, "could not apply live Approval Posture: {error}");
        }
    });
    futures_util::future::join_all(updates).await;
}

async fn update_agent_selection(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let mut request = match decode_session_command::<UpdateAgentSelectionRequest>(
        &state,
        request,
        "Agent Selection update",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    request.selection = match normalize_agent_selection(
        &state,
        request.selection,
        agent_selection_provider_conflict_response,
    ) {
        Ok(selection) => selection,
        Err(response) => return *response,
    };
    let asked = peer.as_deref().map(|peer| PeerSelection {
        peer,
        names_mode: state.operations.names_mode(&request.selection),
    });
    match state
        .sessions
        .apply_agent_selection_command(session_id, request, asked)
    {
        Ok(mutation) => {
            // Cloned out first, in the lock order `SessionStore` states.
            let settings = state.settings.borrow().settings.clone();
            state.operations.settle_actorless_posture(
                state
                    .sessions
                    .reconcile_tree_approval_posture(session_id, &settings),
            );
            if let Some(prompt_id) = mutation.retry_prompt_id {
                state
                    .providers
                    .schedule_prompt(session_id, prompt_id)
                    .expect("stored Sessions retain their Provider actor");
            }
            Json(mutation.selection).into_response()
        }
        Err(AgentSelectionMutationError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(AgentSelectionMutationError::OperationConflict) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::AgentSelectionOperationConflict,
            "Agent Selection operation identity was already used with different content",
        ),
        Err(AgentSelectionMutationError::ProviderConflict) => {
            agent_selection_provider_conflict_response()
        }
        Err(AgentSelectionMutationError::PastCeiling(past)) => past_ceiling_response(past),
        Err(AgentSelectionMutationError::Unrecorded(error)) => {
            tracing::warn!(%session_id, "an Agent Selection was not applied, unrecorded: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn agent_selection_provider_conflict_response() -> Response {
    session_error_response(
        StatusCode::CONFLICT,
        SessionErrorCode::AgentSelectionProviderConflict,
        "An existing Session cannot change Provider",
    )
}

fn landing_agent_selection_provider_conflict_response() -> Response {
    session_error_response(
        StatusCode::CONFLICT,
        SessionErrorCode::AgentSelectionProviderConflict,
        "Landing Agent Selection must use a Provider available on this server",
    )
}

fn normalize_agent_selection(
    state: &AppState,
    selection: AgentSelection,
    provider_conflict_response: fn() -> Response,
) -> std::result::Result<AgentSelection, Box<Response>> {
    state
        .operations
        .normalize_agent_selection(selection)
        .map_err(|refusal| {
            Box::new(agent_selection_refusal_response(
                refusal,
                provider_conflict_response,
            ))
        })
}

fn agent_selection_refusal_response(
    refusal: AgentSelectionRefusal,
    provider_conflict_response: fn() -> Response,
) -> Response {
    match refusal {
        AgentSelectionRefusal::ProviderNotHosted => provider_conflict_response(),
        AgentSelectionRefusal::Invalid(_) => session_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidCommand,
            refusal.to_string(),
        ),
    }
}

async fn admit_prompt(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    // A Client's Prompt is the user's own, so it names no author; only a
    // Peer's Sidekick's carries one.
    let author = match act_author(&state, request.headers()) {
        Ok(author) => author,
        Err(response) => return response,
    };
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let may_read = match reads_forge(&state, request.headers()) {
        Ok(allowed) => allowed,
        Err(response) => return response,
    };
    let mut request =
        match decode_session_command::<AdmitPromptRequest>(&state, request, "Prompt admission")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    if request.delivery == crate::protocol::PromptDelivery::Unknown {
        return too_old_for_this();
    }
    if author.is_some() {
        request.prompt.references.clear();
    }
    if let Some(response) = references::prepare(&state, &mut request.prompt, may_read).await {
        return response;
    }
    match state
        .operations
        .admit_prompt(session_id, request, author, peer.as_deref())
        .await
    {
        // How the Session took it rides beside the Prompt, for a Peer whose
        // Sidekick sent it to tell its Sidekick.
        Ok(StoreOutcome::Created(admitted)) => (
            StatusCode::CREATED,
            [(
                PROMPT_ADMISSION_HEADER,
                HeaderValue::from_static(
                    admitted
                        .delivery
                        .expect("a Prompt newly admitted says how")
                        .name(),
                ),
            )],
            Json(if may_read {
                admitted.prompt
            } else {
                admitted.prompt.without_forge()
            }),
        )
            .into_response(),
        Ok(StoreOutcome::Existing(admitted)) => (
            StatusCode::OK,
            Json(if may_read {
                admitted.prompt
            } else {
                admitted.prompt.without_forge()
            }),
        )
            .into_response(),
        Err(refusal) => prompt_refusal_response(&state, refusal),
    }
}

/// A refused Prompt as the Session API answers one, whether it was to begin a
/// Session or to be admitted to one, in the words the refusal gives itself.
fn prompt_refusal_response(state: &AppState, refusal: PromptRefusal) -> Response {
    let message = refusal.to_string();
    let (status, code) = match refusal {
        PromptRefusal::IssueLink(refusal) => return issues::link_error_response(state, &refusal),
        PromptRefusal::SessionNotFound => {
            (StatusCode::NOT_FOUND, SessionErrorCode::SessionNotFound)
        }
        PromptRefusal::SubagentSession => (StatusCode::CONFLICT, SessionErrorCode::SubagentSession),
        PromptRefusal::EmptyPrompt => (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::EmptyPrompt,
        ),
        PromptRefusal::PromptConflict => (StatusCode::CONFLICT, SessionErrorCode::PromptConflict),
        PromptRefusal::Attachment(refusal) => {
            return attachments::binding_refusal_response(&refusal);
        }
        PromptRefusal::Skill(error) => return skill_catalog_error_response(error),
        PromptRefusal::AgentSelection(refusal) => {
            return agent_selection_refusal_response(
                refusal,
                landing_agent_selection_provider_conflict_response,
            );
        }
        PromptRefusal::UnknownApprovalPosture => return too_old_for_this(),
        PromptRefusal::ApprovalPostureProviderConflict
        | PromptRefusal::ApprovalPostureProviderUnavailable => {
            (StatusCode::CONFLICT, SessionErrorCode::InvalidCommand)
        }
        PromptRefusal::InvalidWorkspace(reason) => return preparation_error(reason),
        PromptRefusal::RepositoryMetadata => (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace,
        ),
        PromptRefusal::RepositoryLabels(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            SessionErrorCode::InvalidCommand,
        ),
        PromptRefusal::SidekickWorkspace => (
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
        ),
        PromptRefusal::PastCeiling(past) => return past_ceiling_response(past),
        PromptRefusal::Storage => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    session_error_response(status, code, message)
}

/// What a Peer is answered with that asked past its Posture Ceiling.
fn past_ceiling_response(past: PastCeiling) -> Response {
    error_response(StatusCode::FORBIDDEN, past.error())
}

fn skill_catalog_error_response(error: SkillCatalogError) -> Response {
    let (status, code) = match error {
        SkillCatalogError::InvalidWorkspace => (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace,
        ),
        SkillCatalogError::ProviderNotHosted(_) => (
            StatusCode::CONFLICT,
            SessionErrorCode::AgentSelectionProviderConflict,
        ),
        SkillCatalogError::InvalidCatalog(_) => (
            StatusCode::BAD_GATEWAY,
            SessionErrorCode::InvalidSkillInvocation,
        ),
        SkillCatalogError::InvalidInvocation(_) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidSkillInvocation,
        ),
    };
    session_error_response(status, code, error.to_string())
}

async fn promote_prompt(
    State(state): State<AppState>,
    AxumPath((session_id, prompt_id)): AxumPath<(SessionId, crate::protocol::PromptId)>,
    headers: HeaderMap,
) -> Response {
    let peer = match brokered::asking_fingerprint(&state, &headers) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    // Carried out as the admission of a steer, so a promotion that fails a
    // check an admission makes is answered as that admission would be.
    match state
        .operations
        .promote_prompt(session_id, prompt_id, peer.as_deref())
        .await
    {
        Ok(prompt) => Json(prompt).into_response(),
        Err(PromotionRefusal::Mutation(error)) => prompt_mutation_response(Err(error)),
        Err(PromotionRefusal::Admission(refusal)) => prompt_refusal_response(&state, refusal),
    }
}

async fn cancel_prompt(
    State(state): State<AppState>,
    AxumPath((session_id, prompt_id)): AxumPath<(SessionId, crate::protocol::PromptId)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    prompt_mutation_response(state.sessions.cancel(session_id, prompt_id))
}

/// What a reader is told of a promotion to steer refused because the
/// Session's Provider takes no steer into a Turn already working (ADR 0087).
pub const STEER_UNSUPPORTED_MESSAGE: &str =
    "This provider does not support steering an active turn";

fn prompt_mutation_response(
    result: std::result::Result<crate::protocol::Prompt, PromptMutationError>,
) -> Response {
    match result {
        Ok(prompt) => Json(prompt).into_response(),
        Err(PromptMutationError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(PromptMutationError::PromptNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::PromptNotFound,
            "Prompt does not exist in this Session",
        ),
        Err(PromptMutationError::PromptNotPending) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::PromptNotPending,
            "Prompt is no longer pending",
        ),
        Err(PromptMutationError::CompactionInProgress) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::CompactionInProgress,
            "A Compaction is running, and its Turn takes no steer; the Prompt stays queued",
        ),
        Err(PromptMutationError::SteerUnsupported) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::InvalidCommand,
            STEER_UNSUPPORTED_MESSAGE,
        ),
        Err(PromptMutationError::PastCeiling(past)) => past_ceiling_response(past),
        Err(PromptMutationError::Unrecorded(_)) => {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn submit_questionnaire(
    State(state): State<AppState>,
    AxumPath((session_id, id)): AxumPath<(SessionId, crate::protocol::QuestionnaireId)>,
    request: Request,
) -> Response {
    let author = match act_author(&state, request.headers()) {
        Ok(author) => author,
        Err(response) => return response,
    };
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    // A submission may carry a secret Answer, so one that does not decode is
    // refused without the decoder's account of it, which would repeat what
    // it was given.
    let submission = match decode_session_command::<crate::protocol::QuestionnaireSubmission>(
        &state,
        request,
        "Questionnaire submission",
    )
    .await
    {
        Ok(submission) => submission,
        Err(response) => return response,
    };
    // A Client answers as the user, so a submission names no author, and one
    // trying to is refused above.
    match state
        .operations
        .answer_questionnaire(session_id, id, submission, author, peer.as_deref())
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(refusal @ AnswerRefusal::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            refusal.to_string(),
        ),
        Err(refusal @ AnswerRefusal::SidekickWorkspace) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
            refusal.to_string(),
        ),
        Err(AnswerRefusal::Storage) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Err(
            refusal @ (AnswerRefusal::QuestionnaireNotFound
            | AnswerRefusal::Closed(_)
            | AnswerRefusal::Mismatch(_)
            | AnswerRefusal::NotDelivered
            | AnswerRefusal::SubmissionFailed(_)),
        ) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::QuestionnaireSubmissionFailed,
            refusal.to_string(),
        ),
    }
}

async fn submit_decision(
    State(state): State<AppState>,
    AxumPath((session_id, id)): AxumPath<(SessionId, crate::protocol::ApprovalId)>,
    headers: HeaderMap,
    Json(decision): Json<crate::protocol::Decision>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if decision == crate::protocol::Decision::Unknown {
        return too_old_for_this();
    }
    match state
        .providers
        .submit_decision(session_id, id, decision)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(message) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::DecisionSubmissionFailed,
            &message,
        ),
    }
}

async fn interrupt_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    let author = match act_author(&state, &headers) {
        Ok(author) => author,
        Err(response) => return response,
    };
    match state
        .operations
        .interrupt_session(session_id, author.as_ref())
        .await
    {
        // Stopping work says everything it has to say by succeeding; a
        // withdrawal has to name the Prompt it withdrew, so the client that
        // asked can put the text back in its own composer (ADR 0024).
        Ok(InterruptOutcome::StoppedWork) => StatusCode::NO_CONTENT.into_response(),
        Ok(withdrawn @ InterruptOutcome::WithdrewPrompt { .. }) => {
            (StatusCode::OK, Json(withdrawn)).into_response()
        }
        Err(refusal) => {
            let (status, code) = match &refusal {
                InterruptRefusal::SessionNotFound => {
                    (StatusCode::NOT_FOUND, SessionErrorCode::SessionNotFound)
                }
                InterruptRefusal::NothingToInterrupt => {
                    (StatusCode::CONFLICT, SessionErrorCode::NothingToInterrupt)
                }
                InterruptRefusal::SubagentStopUnsupported => (
                    StatusCode::CONFLICT,
                    SessionErrorCode::SubagentStopUnsupported,
                ),
                InterruptRefusal::ProviderFailure(_) => (
                    StatusCode::BAD_GATEWAY,
                    SessionErrorCode::InterruptionFailed,
                ),
                InterruptRefusal::SidekickWorkspace => (
                    StatusCode::CONFLICT,
                    SessionErrorCode::SidekickWorkspaceSession,
                ),
                InterruptRefusal::Storage => {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            };
            session_error_response(status, code, refusal.to_string())
        }
        // This Server's own interruption never comes to a kind it does not know.
        Ok(InterruptOutcome::Unknown) => StatusCode::NO_CONTENT.into_response(),
    }
}

/// Asks a Session's Provider to compact its context now, in a Turn of its own
/// (ADR 0041). The request is taken once that Turn opens, so it answers
/// nothing further: the Turn and its Compaction arrive on the Session's
/// stream, and anything that kept the Provider from compacting is recorded on
/// the Turn. Each refusal is typed, so a client can explain it.
async fn compact_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let peer = match brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let request = match decode_session_command::<CompactSessionRequest>(
        &state,
        request,
        "Session compaction",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .providers
        .compact_session(session_id, request, peer.as_deref())
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(CompactSessionError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(CompactSessionError::SubagentSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SubagentSession,
            "A Subagent's context is compacted only when its Provider chooses to",
        ),
        Err(CompactSessionError::Unsupported) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::CompactionUnsupported,
            "This Session's Provider compacts only when it chooses to",
        ),
        Err(CompactSessionError::InstructionsUnsupported) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::CompactionInstructionsUnsupported,
            "This Session's Provider takes no instructions for what a Compaction keeps",
        ),
        Err(CompactSessionError::PendingIntervention) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::PendingIntervention,
            "Session is waiting on an Approval or Questionnaire; answer it before compacting",
        ),
        Err(CompactSessionError::WorkingSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::WorkingSession,
            "Session is Working; compact it once it is idle",
        ),
        Err(CompactSessionError::PastCeiling(past)) => past_ceiling_response(past),
    }
}

/// Asks a Session's Provider what occupies its context now, or answers from
/// the Session's last recorded breakdown while its Provider is not running.
async fn context_breakdown(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.providers.context_breakdown(session_id).await {
        Ok(breakdown) => (StatusCode::OK, Json(breakdown)).into_response(),
        Err(ContextBreakdownError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(ContextBreakdownError::Unsupported) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::ContextBreakdownUnsupported,
            "This session's provider does not say what occupies its context",
        ),
        Err(ContextBreakdownError::NotRunning) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::ContextBreakdownUnavailable,
            "This session's provider is not running and no breakdown was recorded yet; prompt this session to measure it",
        ),
        Err(ContextBreakdownError::RidesAnotherSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::ContextBreakdownUnavailable,
            "This subagent's context is held by its parent's provider, which cannot single it out",
        ),
        Err(ContextBreakdownError::Failed(message)) => session_error_response(
            StatusCode::BAD_GATEWAY,
            SessionErrorCode::ContextBreakdownFailed,
            message,
        ),
    }
}

/// The diffs one of a Session's File Changes keeps (ADR-0085): none where it
/// keeps none, whatever the Activity is, so a Client reads a File Change with
/// no diff alike however it came to have none.
async fn file_change_diffs(
    State(state): State<AppState>,
    AxumPath((session_id, activity_id)): AxumPath<(SessionId, crate::protocol::ActivityId)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state
        .sessions
        .file_change_diffs(session_id, activity_id)
        .await
    {
        Ok(Some(diffs)) => Json(diffs).into_response(),
        Ok(None) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(error) => {
            tracing::warn!("File Change diffs could not be read: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Usage Metrics of every Session living on this Server, and of the
/// Errands it ran. The query rides the body, since its buckets are too many
/// for a query string; the read changes nothing and reads no history in, so
/// it passes no hydration. The Errands it counts are read from storage, and
/// a failure to read them is the Server's.
async fn read_usage_metrics(State(state): State<AppState>, request: Request) -> Response {
    let query =
        match decode_session_command::<UsageMetricsQuery>(&state, request, "Usage Metrics read")
            .await
        {
            Ok(query) => query,
            Err(response) => return response,
        };
    let catalog = state.model_catalog.current();
    let refusal = match state
        .sessions
        .usage_metrics(&query, &catalog, &state.workspace_paths)
        .await
    {
        Ok(report) => return Json(report).into_response(),
        Err(refusal) => refusal,
    };
    let message = match refusal {
        UsageMetricsRefusal::TooManyBuckets => {
            format!("A Usage Metrics query asks for at most {MAX_USAGE_METRICS_BUCKETS} buckets")
        }
        UsageMetricsRefusal::OutOfOrder => {
            "A Usage Metrics query's buckets run out of order".to_owned()
        }
        UsageMetricsRefusal::Overlapping => "A Usage Metrics query's buckets overlap".to_owned(),
        UsageMetricsRefusal::TooManyTopSessions => format!(
            "A Usage Metrics query asks for at most {MAX_USAGE_METRICS_TOP_SESSIONS} top Sessions"
        ),
        UsageMetricsRefusal::Storage => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    session_error_response(
        StatusCode::BAD_REQUEST,
        SessionErrorCode::InvalidUsageMetricsQuery,
        message,
    )
}

/// Insights of every Session living on this Server, on the same terms as
/// its Usage Metrics: the query rides the body, and the read changes nothing
/// and reads no history in. The Tools it counts are read from storage, and
/// a failure to read them is the Server's.
async fn read_insights(State(state): State<AppState>, request: Request) -> Response {
    let query =
        match decode_session_command::<InsightsQuery>(&state, request, "Insights read").await {
            Ok(query) => query,
            Err(response) => return response,
        };
    match state.sessions.insights(&query, &state.cache_rates).await {
        Ok(report) => Json(report).into_response(),
        Err(InsightsRefusal::OutOfOrder) => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidUsageMetricsQuery,
            "An Insights query's interval ends before it begins".to_owned(),
        ),
        Err(InsightsRefusal::Storage) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The most bytes a session command's body may hold.
const SESSION_COMMAND_LIMIT: usize = 64 * 1024;

/// Why a session command larger than [`SESSION_COMMAND_LIMIT`] is refused:
/// the limit, and the command's own size where its sender declared one.
fn oversized_command(command_name: &str, declared: Option<u64>) -> String {
    let limit = SESSION_COMMAND_LIMIT / 1024;
    match declared {
        Some(bytes) => format!(
            "{command_name} command is {} KiB; the most a command may be is {limit} KiB",
            bytes.div_ceil(1024)
        ),
        None => format!("{command_name} command is larger than the {limit} KiB a command may be"),
    }
}

// A rejection is the Response the handler returns as-is, which is the axum
// idiom; boxing it would only add an allocation to every refusal.
#[allow(clippy::result_large_err)]
async fn decode_session_command<T: DeserializeOwned>(
    state: &AppState,
    request: Request,
    command_name: &str,
) -> std::result::Result<T, Response> {
    let body = session_command_body(state, request, command_name).await?;
    typed_session_command(&body, command_name)
}

/// [`decode_session_command`] for a command carrying an Approval Posture,
/// which is refused as its sender's to update where the sender sent back a
/// posture it could not have read (ADR-0093). That is judged on the posture
/// as it was spelled, since once typed it reads as a posture a newer side
/// chose that this Server is too old for.
#[allow(clippy::result_large_err)]
async fn decode_posture_command<T: older_peers::CarriesPosture>(
    state: &AppState,
    request: Request,
    command_name: &str,
) -> std::result::Result<T, Response> {
    let body = session_command_body(state, request, command_name).await?;
    let raw = serde_json::from_slice::<serde_json::Value>(&body)
        .map_err(|_| invalid_command_json(command_name))?;
    if older_peers::posture_sent_back_unread(raw.get(T::POSTURE_FIELD)) {
        return Err(session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::ClientTooOld,
            crate::protocol::CLIENT_TOO_OLD_FOR_THIS_POSTURE,
        ));
    }
    serde_json::from_value(raw).map_err(|_| invalid_command_json(command_name))
}

/// `body` read as the command `T`, or the answer refusing it as not valid
/// JSON.
#[allow(clippy::result_large_err)]
fn typed_session_command<T: DeserializeOwned>(
    body: &[u8],
    command_name: &str,
) -> std::result::Result<T, Response> {
    serde_json::from_slice(body).map_err(|_| invalid_command_json(command_name))
}

/// The answer refusing the command `command_name` as not valid JSON.
fn invalid_command_json(command_name: &str) -> Response {
    session_error_response(
        StatusCode::BAD_REQUEST,
        SessionErrorCode::InvalidCommand,
        format!("{command_name} command is not valid JSON"),
    )
}

/// The body of a Session command, once its sender is authenticated, or the
/// answer refusing it.
#[allow(clippy::result_large_err)]
async fn session_command_body(
    state: &AppState,
    request: Request,
    command_name: &str,
) -> std::result::Result<axum::body::Bytes, Response> {
    if !is_authenticated(request.headers(), &state.descriptor.token) {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    }
    // Read before the body is taken: a refusal says how large the command
    // was where its sender declared it, so a reader who pasted more than a
    // Prompt may carry learns by how much.
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok())
        .and_then(|length| length.parse::<u64>().ok());
    to_bytes(request.into_body(), SESSION_COMMAND_LIMIT)
        .await
        .map_err(|_| {
            session_error_response(
                StatusCode::BAD_REQUEST,
                SessionErrorCode::InvalidCommand,
                oversized_command(command_name, declared),
            )
        })
}

/// Who performs the act a request asks for on the user's behalf, where anyone
/// does: only ever a Sidekick on a Peer, named by the Peer this Server's
/// Serving listener authenticated carrying the act here (ADR 0044). A Client
/// acts as the user, so a request naming anyone else is refused, as is one
/// that is not authenticated at all.
// A rejection is the Response the handler returns as-is, as
// `decode_session_command`'s is.
#[allow(clippy::result_large_err)]
fn act_author(
    state: &AppState,
    headers: &HeaderMap,
) -> std::result::Result<Option<Author>, Response> {
    if !is_authenticated(headers, &state.descriptor.token) {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    }
    state
        .serving
        .forwarded_author(headers)
        .map_err(|ForgedAuthor| client_author_refusal())
}

/// What `headers` are refused with, unless they authenticate an act the user performs
/// alone, naming no one else as its author: no Peer's Sidekick is vouched
/// for performing it (see `serving::takes_an_author`), so one naming any is
/// refused as forged.
fn users_act_refused(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    match act_author(state, headers) {
        Ok(None) => None,
        Ok(Some(_)) => Some(client_author_refusal()),
        Err(response) => Some(response),
    }
}

/// What a Client naming someone else as performing its act is refused with.
fn client_author_refusal() -> Response {
    session_error_response(
        StatusCode::BAD_REQUEST,
        SessionErrorCode::InvalidCommand,
        "A Client acts as the user, so its request names no one else as performing the act; \
         only a paired Peer's Sidekick is named so, by the Server it acts through.",
    )
}

async fn resolve_workspace(State(state): State<AppState>, request: Request) -> Response {
    let own_client = asked_by_own_client(&state, request.headers());
    let request = match decode_session_command::<ResolveWorkspaceRequest>(
        &state,
        request,
        "Workspace resolution",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match resolved_workspace(&state, &request).await {
        Ok(resolved) => {
            if own_client {
                opened_by_own_client(&state, &resolved);
            }
            Json(resolved).into_response()
        }
        Err(response) => response,
    }
}

/// Whether `headers` are those of this machine's own Client, and no Peer's
/// the Serving listener carried here.
fn asked_by_own_client(state: &AppState, headers: &HeaderMap) -> bool {
    matches!(state.serving.forwarded_peer(headers), Ok(None))
}

/// Has the issues of the Repository this machine's own Client opened offered
/// to it, whether or not a Session has yet worked there.
fn opened_by_own_client(state: &AppState, resolved: &crate::protocol::ResolvedWorkspace) {
    if let Some(repository) = &resolved.workspace.repository {
        state.issues.open(crate::issues::WorkspaceRepository {
            workspace_id: resolved.workspace.id.clone(),
            metadata_directory: repository.metadata_directory.clone(),
        });
    }
}

/// What `request` resolves as on this Server, or the refusal a Client asking
/// it is answered with.
// A refusal is the Response a handler returns as-is, as a rejected command's
// is (see `decode_session_command`).
#[allow(clippy::result_large_err)]
async fn resolved_workspace(
    state: &AppState,
    request: &ResolveWorkspaceRequest,
) -> std::result::Result<crate::protocol::ResolvedWorkspace, Response> {
    let known = request
        .workspace_id
        .as_ref()
        .and_then(|id| state.sessions.known_workspace(id))
        .or_else(|| {
            request.workspace_id.as_ref().and_then(|id| {
                state
                    .source_control
                    .workspaces()
                    .into_iter()
                    .find(|workspace| &workspace.id == id)
            })
        });
    let base = match request.base.clone() {
        Some(base) => base,
        None => match state.current_dir.clone() {
            Some(base) => base,
            None => {
                return Err(session_error_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    SessionErrorCode::InvalidWorkspace,
                    "Could not read the Server's current Workspace",
                ));
            }
        },
    };
    let named = known.as_ref().map_or_else(
        || base.join(&request.path),
        |workspace| workspace.path.clone(),
    );
    let resolved = state
        .source_control
        .resolve_selection(&named, known.as_ref(), request)
        .await
        .map_err(|reason| {
            session_error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::InvalidWorkspace,
                reason,
            )
        })?;
    state
        .sessions
        .refresh_repository_labels(&state.source_control)
        .map_err(|error| {
            session_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                SessionErrorCode::InvalidCommand,
                error.to_string(),
            )
        })?;
    Ok(resolved)
}

/// Answers where a Client with no directory of its own to begin in opens,
/// as the desktop app asks once as it opens: the Workspace most recently
/// worked in here that can be opened (see [`recent_workspace`]), or else the
/// directory the Client names to fall back on, resolved as any path a Client
/// names is.
///
/// Whatever is read for the answer is read apart (see [`reads_apart`]) and
/// waited on no longer than [`ServerTimings::root_discovery_wait`]: once for
/// every Workspace tried, all told, and once more for the fallback, so a
/// directory on a mount gone quiet holds a window's opening up no longer
/// than that. A fallback that does not answer in time is answered as the
/// plain directory the Client named, which is all the Client took it for
/// before it asked, rather than refused or waited on.
async fn resolve_recent_workspace(State(state): State<AppState>, request: Request) -> Response {
    let own_client = asked_by_own_client(&state, request.headers());
    let request = match decode_session_command::<crate::protocol::RecentWorkspaceRequest>(
        &state,
        request,
        "Recent Workspace resolution",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let wait = state.timings.root_discovery_wait;
    let recent = tokio::time::timeout(wait, recent_workspace(&state))
        .await
        .ok()
        .flatten();
    if let Some(resolved) = recent {
        return Json(resolved).into_response();
    }
    let fallback = ResolveWorkspaceRequest {
        checkout_id: None,
        remembered_execution_directory: None,
        workspace_id: None,
        base: None,
        path: request.fallback,
    };
    let read = {
        let state = state.clone();
        let fallback = fallback.clone();
        move || async move { resolved_workspace(&state, &fallback).await }
    };
    match tokio::time::timeout(
        wait,
        state.recent_workspace_reads.read(&fallback.path, read),
    )
    .await
    {
        Ok(Ok(Ok(resolved))) => {
            if own_client {
                opened_by_own_client(&state, &resolved);
            }
            Json(resolved).into_response()
        }
        Ok(Ok(Err(refusal))) => refusal,
        Ok(Err(_)) | Err(_) => {
            Json(crate::protocol::ResolvedWorkspace::directory(fallback.path)).into_response()
        }
    }
}

/// The Workspace most recently worked in here that can be opened, resolved
/// as choosing it in the Workspace Picker resolves it with nothing
/// remembered: in its main Worktree, or with a Worktree still to choose for
/// a bare Repository. Each Workspace a top-level Session works in is tried in
/// turn, the most recently worked in first, and one that does not resolve to
/// somewhere a Session could begin is passed over for the next; none where
/// none is left.
///
/// Each is resolved apart (see [`reads_apart`]), since resolving one reads
/// its directory, which on a mount gone quiet never answers: whoever stops
/// waiting on this leaves that reading to end on its own thread, and a
/// Workspace whose reading is still outstanding is passed over.
async fn recent_workspace(state: &AppState) -> Option<crate::protocol::ResolvedWorkspace> {
    for workspace in state.sessions.worked_workspaces() {
        let chosen = ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: None,
            workspace_id: Some(workspace.id),
            base: None,
            path: workspace.path.clone(),
        };
        let resolution = {
            let state = state.clone();
            move || async move { resolved_workspace(&state, &chosen).await.ok() }
        };
        if let Ok(Some(resolved)) = state
            .recent_workspace_reads
            .read(&workspace.path, resolution)
            .await
            && !matches!(
                resolved.execution_status,
                crate::protocol::ExecutionDirectoryStatus::Unavailable { .. }
            )
        {
            return Some(resolved);
        }
    }
    None
}

/// One directory of this Server for the Directory Browser: its root, the
/// root's parent, and its child directories. `~` is read from this Server's
/// home and a relative path from the base the Client gives, as Workspace
/// resolution reads one; a Peer reaches it as it reaches the rest of the
/// Session API, so a Client browsing on a Remote browses the Remote's own.
async fn list_directory(
    State(state): State<AppState>,
    query: std::result::Result<Query<ListDirectoryRequest>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(Query(request)) = query else {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "A directory listing names a path, and at most a base to read it from",
        );
    };
    let base = match request.base {
        Some(base) => base,
        None => match state.current_dir.clone() {
            Some(base) => base,
            None => {
                return session_error_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    SessionErrorCode::InvalidWorkspace,
                    "Could not read the Server's current directory",
                );
            }
        },
    };
    let home = state.workspace_paths.home.clone().map(PathBuf::from);
    let listing = tokio::task::spawn_blocking(move || {
        crate::source_control::list_directory(&request.path, &base, home.as_deref())
    })
    .await;
    match listing {
        Ok(Ok(listing)) => Json(listing).into_response(),
        Ok(Err(reason)) => session_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace,
            reason,
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Answers with this Server's Sidekick Workspace, made first if it is not
/// there yet, resolved as a Workspace a Session can begin in — which is how
/// `/sidekick` opens the Landing there. A Peer reaches it as it reaches the
/// rest of the Session API, so a Client whose Landing stands on a Remote
/// opens that Remote's own.
async fn resolve_sidekick_workspace(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let root = match state.sidekick_workspace.ensure() {
        Ok(root) => root,
        Err(error) => {
            tracing::error!("could not make the Sidekick Workspace: {error:#}");
            return session_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                SessionErrorCode::InvalidWorkspace,
                format!("Could not make the Sidekick Workspace: {error}"),
            );
        }
    };
    // Source control reads it as a directory Workspace of its own, whatever
    // Repository the data root lies within.
    let mut resolved = state.source_control.resolve(&root, None).await;
    state.sessions.dress_workspace(&mut resolved.workspace);
    Json(resolved).into_response()
}

/// Whether whoever `headers` are of may be told what GitHub holds: anyone but a
/// Peer whose Grant withholds `forge:read`, which is told what Sessions link and
/// nothing GitHub said of it (ADR-0114).
#[allow(clippy::result_large_err)]
fn reads_forge(state: &AppState, headers: &HeaderMap) -> std::result::Result<bool, Response> {
    Ok(brokered::asking_peer(state, headers)?.is_none_or(|peer| {
        peer.grant
            .allows(crate::protocol::PeerCapability::ForgeRead)
    }))
}

async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<crate::protocol::ListSessionsQuery>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let workspace = match (query.workspace_id, query.workspace) {
        (Some(id), None) => Some(crate::protocol::WorkspaceId(id)),
        (None, Some(path)) => {
            let Ok(path) = crate::paths::canonical(path) else {
                return session_error_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    SessionErrorCode::InvalidWorkspace,
                    "Workspace filter must be an existing local directory",
                );
            };
            if !path.is_dir() {
                return session_error_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    SessionErrorCode::InvalidWorkspace,
                    "Workspace filter must be an existing local directory",
                );
            }
            Some(state.source_control.resolve(&path, None).await.workspace.id)
        }
        (None, None) => None,
        _ => {
            return session_error_response(
                StatusCode::BAD_REQUEST,
                SessionErrorCode::InvalidCommand,
                "Choose a Workspace identity or directory filter",
            );
        }
    };
    let listing = state.sessions.list(workspace.as_ref());
    match reads_forge(&state, &headers) {
        Ok(true) => Json(listing).into_response(),
        Ok(false) => {
            Json(crate::protocol::SessionListing(listing).without_forge().0).into_response()
        }
        Err(response) => response,
    }
}

/// Every Workspace this Server knows, spelled in its own paths, as a
/// Sidekick's `list_workspaces` lists them — asked by a Peer for its own
/// Sidekick's listing of this Server's Workspaces.
async fn list_workspaces(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.operations.workspace_listing()).into_response()
}

/// All Session-specific HTTP operations enter through one hydration boundary.
/// Delete needs identities only; it deliberately races safely with hydration.
async fn hydrate_session_request(
    State(state): State<AppState>,
    AxumPath(parameters): AxumPath<std::collections::HashMap<String, String>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    if !is_authenticated(request.headers(), &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Held until it is answered, however long the act it asks for waits.
    let mut _in_use = None;
    if request.method() != axum::http::Method::DELETE {
        let session_id = parameters
            .get("session_id")
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(SessionId::from_uuid);
        if let Some(id) = session_id {
            match state.sessions.hydrate(id).await {
                Ok(in_use) => _in_use = Some(in_use),
                Err(error) => {
                    tracing::warn!(session_id = %id, "Session hydration failed: {error}");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
        }
    }
    next.run(request).await
}

async fn read_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let reads = match reads_forge(&state, &headers) {
        Ok(reads) => reads,
        Err(response) => return response,
    };
    match state.sessions.snapshot(session_id) {
        Some(snapshot) if reads => Json(snapshot).into_response(),
        Some(snapshot) => Json(snapshot.without_forge()).into_response(),
        None => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
    }
}

/// One Session with the summary its listing reads it by, as they stood in one
/// moment — asked by a Peer following the work its own Sidekick set going
/// here, for the final Message of a Turn it reports.
async fn read_session_with_summary(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let reads = match reads_forge(&state, &headers) {
        Ok(reads) => reads,
        Err(response) => return response,
    };
    match state.operations.session_here(session_id).await {
        Ok(read) if reads => Json(read).into_response(),
        Ok(read) => Json(read.without_forge()).into_response(),
        Err(operations::SessionReadRefusal::NotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(operations::SessionReadRefusal::Unreadable) => session_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::SessionUnreadable,
            "Session is held on this server, but what it stored of it could not be read",
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A reading of one Session, windowed here, where the Session lives, so only
/// the slice asked for is answered — asked by a Peer for its own Sidekick's
/// reading of a Session here (ADR 0049). An answer running past the bytes its
/// asker said it reads of one is refused rather than sent.
async fn read_session_reading(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    query: std::result::Result<Query<SessionReadingQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some((request, within)) = query
        .ok()
        .and_then(|Query(query)| Some((query.request()?, query.within)))
    else {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "A reading asks for a window of Turns or one entry whole, not both, each as a \
             reading spells it",
        );
    };
    let answer = match state.operations.reading_here(session_id, &request).await {
        Ok(answer) => answer,
        Err(operations::SessionReadRefusal::NotFound) => {
            return session_error_response(
                StatusCode::NOT_FOUND,
                SessionErrorCode::SessionNotFound,
                "Session does not exist on this server instance",
            );
        }
        Err(operations::SessionReadRefusal::Unreadable) => {
            return session_error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::SessionUnreadable,
                "Session is held on this server, but what it stored of it could not be read",
            );
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let body = serde_json::to_vec(&answer).expect("a reading always serializes");
    if let Some(within) = within.filter(|within| body.len() > *within) {
        return session_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            SessionErrorCode::ReadingTooLarge,
            format!(
                "The reading runs to {} bytes, past the {within} it was asked within",
                body.len()
            ),
        );
    }
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// The outline of the tree a Session belongs to, read in one moment — asked
/// by a Peer following the work its own Sidekick set going here.
async fn read_session_tree_outline(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state
        .outlines_served
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    match state.sessions.tree_outline(session_id).await {
        Ok(Some(outline)) => Json(outline).into_response(),
        Ok(None) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(error) => {
            tracing::warn!(%session_id, "a Session tree's outline could not be read: {error}");
            session_error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::SessionUnreadable,
                "Session is held on this server, but what it stored of it could not be read",
            )
        }
    }
}

async fn delete_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    let peer = match brokered::asking_peer(&state, &headers) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    // A Peer deleting a Subagent it gave up spawning, its answer lost, finds
    // the spawn landed or not: never deleted before it lands.
    if let Some(peer) = &peer {
        state
            .sessions
            .peer_spawn_settled(&peer.fingerprint, session_id)
            .await;
    }
    // A remote brokered Subagent goes with its parent on the Peer that owns
    // it, so only that Peer deletes it, and whatever works in it with it; to
    // anyone else here it is a Subagent's Session, deleted with its parent
    // (ADR-0095).
    let deleted = match (state.sessions.owning_peer(session_id), peer) {
        (Some(owner), Some(peer)) if owner == peer.fingerprint => {
            state.sessions.delete_owned_by_peer(session_id, &owner)
        }
        (Some(_), Some(_)) => return brokered::not_owning_peer("delete it"),
        _ => state.sessions.delete(session_id),
    };
    match deleted {
        Ok(deleted) => {
            settle_deletion(&state, deleted).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(DeleteSessionError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(DeleteSessionError::SubagentSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SubagentSession,
            "A Subagent's Session is deleted with its parent",
        ),
        Err(DeleteSessionError::WorkingSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::WorkingSession,
            "A Working Session or Subagent cannot be deleted",
        ),
        Err(DeleteSessionError::Storage(error)) => {
            tracing::warn!(%session_id, "a Session could not be deleted from storage: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Lets go of what a deletion left nothing to serve: where its pending Moves
/// were bound, the Provider actors it took, and the Managed Worktrees of its
/// Repositories no Session references now, which are Reclaimed — looked at
/// only once those actors are closed, since an actor still running may hold
/// its Worktree's Repository, and a Repository held is passed over until the
/// next scheduled pass.
async fn settle_deletion(state: &AppState, deleted: crate::sessions::DeletedSession) {
    for destination in &deleted.abandoned {
        state
            .operations
            .check_abandoned_destination(destination)
            .await;
    }
    for owner in deleted.actor_owners {
        state.providers.close_session(owner).await;
    }
    for repository in deleted.repositories {
        state
            .orphan_checks
            .spawn(repository, std::future::ready(()));
    }
    // What the deletion took on Remotes goes there too (ADR-0095).
    state
        .operations
        .delete_remote_subagents(deleted.remote_subagents)
        .await;
}

/// Sets a Session aside as done for now, or brings it back. The intent is the
/// request's to state rather than the server's to infer, so a client acting on
/// a stale listing cannot flip a Session it meant to leave alone.
async fn settle_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let author = match act_author(&state, request.headers()) {
        Ok(author) => author,
        Err(response) => return response,
    };
    let settlement =
        match decode_session_command::<SettleSessionRequest>(&state, request, "Session settlement")
            .await
        {
            Ok(settlement) => settlement,
            Err(response) => return response,
        };
    match state
        .operations
        .settle_session(session_id, settlement.settled, author.as_ref())
        .await
    {
        Ok(summary) => Json(summary).into_response(),
        Err(refusal @ SettleRefusal::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            refusal.to_string(),
        ),
        Err(refusal @ SettleRefusal::SidekickWorkspace) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
            refusal.to_string(),
        ),
        Err(refusal @ SettleRefusal::SubagentSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SubagentSession,
            refusal.to_string(),
        ),
        Err(SettleRefusal::Storage) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Sets a Session's Icon to the user's own choice from the Icon Catalog,
/// refused where the Catalog does not carry the named entry. Answers with the
/// same `TitleChanged` catalog change a derived Icon publishes, so every
/// client's existing apply path repaints from it.
async fn set_session_icon(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<SetSessionIconRequest>(
        &state,
        request,
        "Session Icon",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.sessions.set_icon(session_id, &request.icon) {
        Ok(summary) => Json(summary).into_response(),
        Err(SetIconError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(SetIconError::UnknownIcon) => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidIcon,
            format!("`{}` is not an Icon Catalog name", request.icon),
        ),
        Err(SetIconError::Storage) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Renames a Session to a Title the user wrote, refused where nothing is left
/// of it once folded to one line or more than a Title may carry is. Answers
/// with the same `TitleChanged` catalog change a derived Title publishes.
async fn set_session_title(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let request =
        match decode_session_command::<SetSessionTitleRequest>(&state, request, "Session Title")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .operations
        .rename_session(session_id, &request.title)
        .await
    {
        Ok(summary) => Json(summary).into_response(),
        Err(SetTitleError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(SetTitleError::Blank) => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidTitle,
            "A Title cannot be blank",
        ),
        Err(SetTitleError::TooLong(chars)) => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidTitle,
            crate::protocol::title_too_long(chars),
        ),
        Err(SetTitleError::Storage) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Moves a Session to another directory of this Server, for the act's
/// author where a Sidekick performs it (ADR 0059). Answers what came of the
/// Move; a refusal leaves the Session where it was.
async fn move_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let author = match act_author(&state, request.headers()) {
        Ok(author) => author,
        Err(response) => return response,
    };
    // A tree a Peer heads here Moves for that Peer and for this Server's own
    // user, and for no other Peer (ADR-0095).
    if let Some(owner) = state.sessions.owning_peer_of_tree(session_id) {
        match brokered::asking_peer(&state, request.headers()) {
            Ok(Some(peer)) if peer.fingerprint != owner => {
                return brokered::not_owning_peer("move it");
            }
            Ok(_) => {}
            Err(response) => return response,
        }
    }
    let request =
        match decode_session_command::<MoveSessionRequest>(&state, request, "Session Move").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .operations
        .move_session(session_id, request.destination, author.as_ref())
        .await
    {
        Ok(outcome) => Json(outcome).into_response(),
        Err(refusal) => move_refusal(&refusal),
    }
}

/// The answer a Move is refused with.
fn move_refusal(refusal: &MoveRefusal) -> Response {
    let (status, code) = match refusal {
        MoveRefusal::SessionNotFound => (StatusCode::NOT_FOUND, SessionErrorCode::SessionNotFound),
        MoveRefusal::NativeSubagent => (StatusCode::CONFLICT, SessionErrorCode::SubagentSession),
        MoveRefusal::ProviderCannotMove { .. } | MoveRefusal::ProviderNotHosted { .. } => {
            (StatusCode::CONFLICT, SessionErrorCode::MoveUnsupported)
        }
        MoveRefusal::SidekickSession
        | MoveRefusal::AnotherSidekicksSubagent
        | MoveRefusal::SidekickDestination => (
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
        ),
        MoveRefusal::Destination(_) | MoveRefusal::BareRepository | MoveRefusal::BeyondAgent(_) => {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::InvalidWorkspace,
            )
        }
        MoveRefusal::Storage => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    session_error_response(status, code, refusal.to_string())
}

/// Answers whether this Server would derive a Title proposal for a Session if
/// asked, as its own derivation Setting decides — which a Client reaching a
/// Remote's Session cannot read for itself.
async fn title_proposal_offer(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.operations.title_proposal_offered(session_id).await {
        Ok(offered) => Json(SessionTitleProposalOffer { offered }).into_response(),
        Err(refusal) => title_proposal_refusal(refusal),
    }
}

/// Derives a Title proposal from a Session's Prompts so far and answers it,
/// storing nothing: the user keeps it by renaming the Session to it. The
/// Errand runs while the request waits, so a Client that stops waiting
/// abandons it.
async fn propose_session_title(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.operations.propose_title(session_id).await {
        Ok(title) => Json(SessionTitleProposal { title }).into_response(),
        Err(refusal) => title_proposal_refusal(refusal),
    }
}

/// The answer a Title proposal — or the question of whether one is offered —
/// is refused with.
fn title_proposal_refusal(refusal: ProposalRefusal) -> Response {
    match refusal {
        ProposalRefusal::SessionNotFound => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        ProposalRefusal::Storage => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        ProposalRefusal::Withheld => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::TitleProposalWithheld,
            "Title derivation is turned off for this Session",
        ),
        ProposalRefusal::Failed(message) => session_error_response(
            StatusCode::BAD_GATEWAY,
            SessionErrorCode::TitleProposalFailed,
            message,
        ),
    }
}

/// Sets a Workspace's Icon to the user's own choice from the Icon Catalog,
/// refused where the Catalog does not carry the named entry or where this
/// server does not know the named Workspace at all. Routed to the
/// Workspace's own Origin exactly like a Session's chosen Icon is routed to
/// its Session's Origin (see `ManagedClient::set_workspace_icon` in
/// `managed_client.rs`); answers with the same `WorkspaceIconChanged` catalog
/// change [`SessionStore::commit_workspace_icon`] publishes for a derived
/// one, so the choosing client and every other client repaint from it.
async fn set_workspace_icon(State(state): State<AppState>, request: Request) -> Response {
    let request =
        match decode_session_command::<SetWorkspaceIconRequest>(&state, request, "Workspace Icon")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .sessions
        .set_workspace_icon(&request.workspace_id, &request.icon)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(SetWorkspaceIconError::WorkspaceNotFound) => session_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace,
            format!(
                "`{}` is not a Workspace this server knows",
                request.workspace_id.0
            ),
        ),
        Err(SetWorkspaceIconError::UnknownIcon) => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidIcon,
            format!("`{}` is not an Icon Catalog name", request.icon),
        ),
    }
}

/// Sets a Workspace's Description to the user's own text, or clears it where
/// the text is blank, refused where this server cannot tell the named
/// Workspace is its own or the text runs longer than a Description may.
/// Routed to the Workspace's own Origin exactly like its chosen Icon (see
/// `ManagedClient::set_workspace_description` in `managed_client.rs`), so a
/// Peer may ask it of the Serving machine's Workspaces; answers with the same
/// `WorkspaceDescriptionChanged` catalog change a derived Description
/// publishes, so every client repaints from it.
///
/// A Workspace no Session has been begun in yet — a fresh Landing's — is one
/// this server knows only by resolving where the request says it is
/// presented, the way it resolves any Workspace and the way a Sidekick's
/// `set_workspace_description` resolves a directory (see
/// `SessionOperations::workspace_at`); it is taken as the named one only
/// where that resolution names it.
async fn set_workspace_description(State(state): State<AppState>, request: Request) -> Response {
    // A Peer's Sidekick may describe a Workspace here as its user may, except
    // this Server's own Sidekick Workspace.
    let author = match act_author(&state, request.headers()) {
        Ok(author) => author,
        Err(response) => return response,
    };
    let request = match decode_session_command::<SetWorkspaceDescriptionRequest>(
        &state,
        request,
        "Workspace Description",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .operations
        .describe_workspace(
            &request.workspace_id,
            &request.description,
            request.path.as_deref(),
            author.as_ref(),
        )
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(DescriptionRefusal::Store(
            error @ SetWorkspaceDescriptionError::WorkspaceNotFound(_),
        )) => session_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace,
            error.to_string(),
        ),
        Err(DescriptionRefusal::Store(error @ SetWorkspaceDescriptionError::TooLong { .. })) => {
            session_error_response(
                StatusCode::BAD_REQUEST,
                SessionErrorCode::InvalidDescription,
                error.to_string(),
            )
        }
        Err(refusal @ DescriptionRefusal::SidekickWorkspace) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
            refusal.to_string(),
        ),
    }
}

/// Clones a Repository URL directly within one of this Server's Workspace
/// Roots for a Sidekick on a Peer, by the very operation this Server's own
/// Sidekick's `clone_workspace` Clones by — this Server's own Roots, and
/// every rule its own Clone keeps — and answers the Workspace made, with the
/// paths it is spelled in, or the refusal in this Server's own words. A Clone
/// is a Sidekick's act, so a Client's request, which names no one, is
/// refused; and one a Peer asks is seen through though the Peer stops
/// listening, since it may have been done all the same once it was asked,
/// until this Server begins to stop, which stops it (see
/// `SessionOperations::clone_workspace_detached`).
async fn clone_workspace(State(state): State<AppState>, request: Request) -> Response {
    let author = match act_author(&state, request.headers()) {
        Ok(Some(author)) => author,
        Ok(None) => {
            return session_error_response(
                StatusCode::FORBIDDEN,
                SessionErrorCode::InvalidCommand,
                "A Clone is a Sidekick's act, so a Client's request for one is refused; a \
                 Sidekick on this machine or on a Peer Clones through clone_workspace.",
            );
        }
        Err(response) => return response,
    };
    let request =
        match decode_session_command::<CloneWorkspaceRequest>(&state, request, "Clone").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .operations
        .clone_workspace_detached(request, author)
        .await
    {
        // Spelled as this Server's Workspace listing spells its paths.
        Ok(workspace) => Json(ClonedWorkspace {
            workspace_paths: crate::paths::discover_workspace_paths(),
            workspace,
        })
        .into_response(),
        Err(
            refusal @ (CloneRefusal::SidekickWorkspace { .. }
            | CloneRefusal::SidekickWorkspacePlace { .. }),
        ) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
            refusal.to_string(),
        ),
        Err(refusal @ CloneRefusal::Stopped { .. }) => session_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionErrorCode::CloneRefused,
            refusal.to_string(),
        ),
        Err(refusal) => session_error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::CloneRefused,
            refusal.to_string(),
        ),
    }
}

/// Records that a Client has this root Session open in its main view.
async fn view_session(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let viewed =
        match decode_session_command::<ViewSessionRequest>(&state, request, "Session viewed").await
        {
            Ok(viewed) => viewed,
            Err(response) => return response,
        };
    match state.sessions.view(session_id, viewed) {
        Ok(summary) => Json(summary).into_response(),
        Err(crate::sessions::ViewSessionError::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        ),
        Err(crate::sessions::ViewSessionError::SubagentSession) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SubagentSession,
            "A Subagent's Session does not carry Viewed state",
        ),
    }
}

async fn session_events(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let reads = match reads_forge(&state, &headers) {
        Ok(reads) => reads,
        Err(response) => return response,
    };
    let Some(mut feed) = state.sessions.subscribe(session_id) else {
        return session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        );
    };
    let told: fn(SessionUpdate) -> SessionUpdate = if reads {
        std::convert::identity
    } else {
        feed.snapshot = feed.snapshot.without_forge();
        SessionUpdate::without_forge
    };
    Sse::new(session_event_stream(
        feed,
        shutdown,
        state.timings.sse_keepalive_interval,
        told,
    ))
    .into_response()
}

fn session_event_stream(
    feed: SessionFeed,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive_interval: Duration,
    told: fn(SessionUpdate) -> SessionUpdate,
) -> impl futures_util::Stream<Item = std::result::Result<Event, std::convert::Infallible>> {
    let revision = feed.snapshot.revision;
    snapshot_first_event_stream(
        feed.snapshot,
        revision,
        feed.updates,
        shutdown,
        keepalive_interval,
        RevisionedEventProtocol {
            event_names: RevisionedEventNames {
                snapshot: SESSION_SNAPSHOT_EVENT,
                update: SESSION_UPDATED_EVENT,
            },
            update_revision: |update| update.revision,
            told,
        },
    )
}

/// The live tree the Session belongs to, headed by its top-level Session
/// whichever Session in the tree is asked through — a snapshot, then every
/// change to it, beside the Session's own event stream.
async fn subagent_tree_events(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // The hydration boundary has read back the tree `session_id` belongs to;
    // the Sessions of it whose histories are not read are drawn from what
    // was stored of them.
    if let Err(error) = state.sessions.prepare_subagent_tree(session_id).await {
        tracing::warn!("Session hydration failed: {error}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let Some(feed) = state.sessions.subscribe_subagent_tree(session_id) else {
        return session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "Session does not exist on this server instance",
        );
    };
    let revision = feed.snapshot.revision;
    Sse::new(snapshot_first_event_stream(
        feed.snapshot,
        revision,
        feed.updates,
        shutdown,
        state.timings.sse_keepalive_interval,
        RevisionedEventProtocol {
            event_names: RevisionedEventNames {
                snapshot: SUBAGENT_TREE_SNAPSHOT_EVENT,
                update: SUBAGENT_TREE_UPDATED_EVENT,
            },
            update_revision: |update: &SubagentTreeUpdate| update.revision,
            told: std::convert::identity,
        },
    ))
    .into_response()
}

#[derive(Clone, Copy)]
struct RevisionedEventNames {
    snapshot: &'static str,
    update: &'static str,
}

struct RevisionedEventProtocol<Update, Revision> {
    event_names: RevisionedEventNames,
    update_revision: fn(&Update) -> Revision,
    /// Each update as the reader is told of it.
    told: fn(Update) -> Update,
}

trait StreamRevision: Copy {
    fn immediately_follows(self, previous: Self) -> bool;
    fn event_id(self) -> String;
}

impl StreamRevision for SessionRevision {
    fn immediately_follows(self, previous: Self) -> bool {
        SessionRevision::immediately_follows(self, previous)
    }

    fn event_id(self) -> String {
        self.0.to_string()
    }
}

impl StreamRevision for SubagentTreeRevision {
    fn immediately_follows(self, previous: Self) -> bool {
        SubagentTreeRevision::immediately_follows(self, previous)
    }

    fn event_id(self) -> String {
        self.0.to_string()
    }
}

impl StreamRevision for SessionCatalogRevision {
    fn immediately_follows(self, previous: Self) -> bool {
        SessionCatalogRevision::immediately_follows(self, previous)
    }

    fn event_id(self) -> String {
        self.0.to_string()
    }
}

fn snapshot_first_event_stream<Snapshot, Update, Revision>(
    snapshot: Snapshot,
    snapshot_revision: Revision,
    updates: broadcast::Receiver<Update>,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive_interval: Duration,
    protocol: RevisionedEventProtocol<Update, Revision>,
) -> impl futures_util::Stream<Item = std::result::Result<Event, std::convert::Infallible>>
where
    Snapshot: serde::Serialize,
    Update: Clone + serde::Serialize,
    Revision: StreamRevision,
{
    let event_names = protocol.event_names;
    let update_revision = protocol.update_revision;
    let told = protocol.told;
    let snapshot_event = Event::default()
        .event(event_names.snapshot)
        .id(snapshot_revision.event_id())
        .json_data(snapshot)
        .expect("snapshot payloads always serialize");
    stream::once(async move { Ok::<_, std::convert::Infallible>(snapshot_event) }).chain(
        stream::unfold(
            (
                tokio::time::interval_at(Instant::now() + keepalive_interval, keepalive_interval),
                shutdown,
                updates,
                snapshot_revision,
            ),
            move |(mut keepalive, mut shutdown, mut updates, delivered_revision)| async move {
                if shutdown.borrow().is_some() {
                    return None;
                }
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        let _ = changed;
                        None
                    }
                    received = updates.recv() => {
                        let update = match received {
                            Ok(update) => update,
                            Err(broadcast::error::RecvError::Closed | broadcast::error::RecvError::Lagged(_)) => return None,
                        };
                        let next_revision = update_revision(&update);
                        if !next_revision.immediately_follows(delivered_revision) {
                            return None;
                        }
                        let event = Event::default()
                            .event(event_names.update)
                            .id(next_revision.event_id())
                            .json_data(told(update))
                            .expect("update payloads always serialize");
                        Some((
                            Ok::<_, std::convert::Infallible>(event),
                            (keepalive, shutdown, updates, next_revision),
                        ))
                    }
                    _ = keepalive.tick() => Some((
                        Ok::<_, std::convert::Infallible>(
                            Event::default().comment("keep-alive"),
                        ),
                        (keepalive, shutdown, updates, delivered_revision),
                    )),
                }
            },
        ),
    )
}

/// A Session error as every route answers one: its code and message in the
/// body, and its code again in [`SESSION_ERROR_CODE_HEADER`], which a body-less
/// answer keeps.
/// The answer to a request naming a kind of value this Server does not know,
/// sent by a newer side: that this Server is too old for it (ADR-0078).
fn too_old_for_this() -> Response {
    session_error_response(
        StatusCode::BAD_REQUEST,
        SessionErrorCode::ServerTooOld,
        crate::protocol::TOO_OLD_FOR_THIS,
    )
}

pub(crate) fn session_error_response(
    status: StatusCode,
    code: SessionErrorCode,
    message: impl Into<String>,
) -> Response {
    error_response(status, SessionError::new(code, message))
}

/// `error` answered as [`session_error_response`] answers a Session error.
pub(crate) fn error_response(status: StatusCode, error: SessionError) -> Response {
    let code_header = HeaderValue::from_str(&error.code.wire_name())
        .expect("a Session error code's wire name is a valid header value");
    (
        status,
        [(SESSION_ERROR_CODE_HEADER, code_header)],
        Json(error),
    )
        .into_response()
}

/// Stops the Server for the client that asks. A Manual stop is answered
/// only once it is recorded for the Channel, since only then is it final for
/// every Server launched before it; one that could not be recorded is
/// answered as a failure, with why, though the Server stops all the same.
async fn stop_server(State(state): State<AppState>, request: Request) -> Response {
    if !is_authenticated(request.headers(), &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(body) = to_bytes(request.into_body(), 16 * 1024).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(request) = serde_json::from_slice::<ServerShutdown>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if request.instance_id != state.descriptor.identity.instance_id {
        return StatusCode::CONFLICT.into_response();
    }

    let manual = request.reason == ShutdownReason::Manual;
    state.shutdown.request(request);
    if manual && let Err(reason) = state.shutdown.manual_stop_recorded().await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "the server is stopping, but its manual stop could not be recorded, so a server \
                 launched before the stop may serve the channel in its place: {reason}"
            ),
        )
            .into_response();
    }
    StatusCode::ACCEPTED.into_response()
}

fn is_authenticated(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("Bearer {token}"))
}

fn write_descriptor(path: &Path, descriptor: &RuntimeDescriptor) -> Result<()> {
    let mut contents = serde_json::to_vec(descriptor).context("encode runtime descriptor")?;
    contents.push(b'\n');
    publish_runtime_file(path, "runtime descriptor", &contents)
}

/// Runs `work` on a thread of its own that nothing waits on, answering what
/// it found once it has. File I/O in a state directory that does not answer
/// — on a mount gone away, say — waits for as long as the directory does, so
/// a Server never does it where the wait would hold anything up: not on the
/// runtime's workers, and not on its blocking pool, whose tasks the runtime
/// waits out as it shuts down. Whoever awaits the answer bounds how long it
/// waits, and a thread still waiting on the directory ends with the process.
fn off_thread<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<oneshot::Receiver<T>> {
    let (answer, answered) = oneshot::channel();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = answer.send(work());
        })?;
    Ok(answered)
}

/// Runs `work`, a write to the Channel's state directory, off the runtime as
/// [`off_thread`] does, holding `elected` — this Server's hold on the
/// Channel's election — until the write is done. However long the write
/// takes, and whoever stops waiting on it, no successor is elected before it
/// lands, so it can never undo anything a successor wrote; should the process
/// end first, the write ends with it, unlanded, as the election is let go.
fn write_while_elected<T: Send + 'static>(
    elected: Arc<election::Holding>,
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<oneshot::Receiver<T>> {
    off_thread(name, move || {
        let written = work();
        drop(elected);
        written
    })
}

/// Removes this Server's runtime descriptor as it stops, where it still
/// names this instance, waiting on the removal until `until` at the latest.
/// Best effort: a descriptor left in place names a Server that is gone, as a
/// crash leaves it, and the next Server elected replaces it. The removal
/// holds the election while it runs (`write_while_elected`), so a removal
/// still waiting on a directory that does not answer once this gives up on
/// it keeps the election held until it is done, or the process ends.
async fn remove_own_descriptor(
    path: PathBuf,
    instance_id: Uuid,
    until: Instant,
    elected: Arc<election::Holding>,
) {
    let removal = write_while_elected(elected, "shaman-descriptor", move || {
        remove_descriptor_naming(&path, instance_id);
    });
    let removed = match removal {
        Ok(removed) => removed,
        Err(error) => {
            tracing::warn!("could not begin removing the runtime descriptor; leaving it: {error}");
            return;
        }
    };
    if tokio::time::timeout_at(until, removed).await.is_err() {
        tracing::warn!(
            "the runtime descriptor did not answer before the stop's overrun ran out; the \
             election is held until its removal is done, or this process ends"
        );
    }
}

/// Removes the runtime descriptor at `path` where it names `instance_id`.
fn remove_descriptor_naming(path: &Path, instance_id: Uuid) {
    // Read only where it is a regular file, so a descriptor replaced by
    // anything else — a FIFO, which would never answer — is left alone.
    let names_instance =
        |path: &Path| election::published_regular_instance(path) == Ok(Some(instance_id));
    if !names_instance(path) {
        return;
    }

    // Move the exact path entry aside before deleting it. If another writer replaced the
    // descriptor after the first identity check, the quarantined file will fail the second check
    // and be restored without overwriting anything newer at the canonical path.
    let quarantine_path = path.with_extension(format!(
        "cleanup-{}-{}",
        instance_id,
        Uuid::new_v4().simple()
    ));
    if fs::rename(path, &quarantine_path).is_err() {
        return;
    }

    if names_instance(&quarantine_path) {
        let _ = fs::remove_file(&quarantine_path);
        return;
    }

    if fs::hard_link(&quarantine_path, path).is_ok() {
        let _ = fs::remove_file(&quarantine_path);
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{StreamExt, pin_mut};

    use super::*;

    /// A Ready Server's shutdown controller, recording its Manual stops in
    /// `state_dir`.
    fn ready_controller(state_dir: &Path) -> ShutdownController {
        let (shutdown, _) = oneshot::channel();
        ShutdownController {
            lifecycle: watch::channel(LifecycleState::Ready).0,
            shutdown_intent: watch::channel(None).0,
            shutdown: Arc::new(Mutex::new(Some(shutdown))),
            provider_shutdown: watch::channel(false).0,
            stopping_since: watch::channel(None).0,
            stopping_hooks: Arc::default(),
            provider_updates: ProviderUpdateGate::new(),
            shutdown_grace: Duration::ZERO,
            last_stop_path: state_dir.join("last-stop.json"),
            election: std::sync::Weak::new(),
            stop_record: watch::channel(StopRecordState::Unrecorded).0,
        }
    }

    /// A write to the Channel's state directory that outlasts every wait on
    /// it — one stuck on a directory that does not answer — keeps the
    /// Channel's election held after the Server has let go of its own hold,
    /// so no successor is elected while the write may still land over what
    /// the successor publishes; the election goes once the write is done.
    #[tokio::test]
    async fn a_write_still_landing_keeps_the_election_from_any_successor() {
        let state = tempfile::tempdir().expect("create state directory");
        let lock_path = state.path().join("server.lock");
        let lock = election::ElectionLock::open(&lock_path).expect("open the lock");
        lock.take(Duration::ZERO).await.expect("take the lock");
        let holding = Arc::new(election::Holding::new(Arc::new(lock)));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let written = write_while_elected(holding.clone(), "shaman-test-write", move || {
            let _ = released.recv();
        })
        .expect("begin the write");

        drop(holding);
        let successor = election::ElectionLock::open(&lock_path).expect("open the lock again");
        assert!(
            successor.take(Duration::ZERO).await.is_err(),
            "no successor is elected while the stopped Server's write may still land"
        );
        release.send(()).expect("the write waits for its release");
        written.await.expect("the write answers");
        successor
            .take(Duration::ZERO)
            .await
            .expect("the successor is elected once the write is done");
    }

    /// A Manual stop accepted once the Server no longer holds the Channel's
    /// election — its stop already over — records nothing, and is answered
    /// as a stop that could not be recorded: a record written then could
    /// overwrite a successor's.
    #[tokio::test]
    async fn a_stop_accepted_without_the_election_records_nothing() {
        let state = tempfile::tempdir().expect("create state directory");
        let controller = ready_controller(state.path());
        controller.request(ServerShutdown {
            instance_id: Uuid::new_v4(),
            reason: ShutdownReason::Manual,
        });
        assert!(
            controller.manual_stop_recorded().await.is_err(),
            "the stop is answered as unrecorded"
        );
        assert!(
            !state.path().join("last-stop.json").exists(),
            "nothing is written for the Channel without its election"
        );
    }

    /// A lifecycle stream attaching just as the Server's stop is accepted —
    /// between subscribing to the stop and looking at the Server — is either
    /// refused or hears of the stop. Attached holding a stop it had already
    /// seen, it would wait for a change that never comes, and hold the
    /// graceful stop up for as long as its client stayed connected.
    #[tokio::test]
    async fn a_lifecycle_stream_attaching_as_the_server_stops_never_misses_the_stop() {
        let state = tempfile::tempdir().expect("create state directory");
        let stop = ServerShutdown {
            instance_id: Uuid::new_v4(),
            reason: ShutdownReason::Replacement,
        };

        let attached = ready_controller(state.path())
            .attach_lifecycle_stream()
            .expect("a Ready Server attaches a lifecycle stream");
        assert!(attached.borrow().is_none());

        let controller = ready_controller(state.path());
        let racing = controller.attach_lifecycle_stream_after(|| controller.request(stop.clone()));
        if let Some(intent) = racing {
            assert!(
                intent.has_changed().expect("the controller is alive"),
                "a stream attached as the Server stops hears of the stop"
            );
        }
        assert!(
            controller.attach_lifecycle_stream().is_none(),
            "a stopping Server attaches no lifecycle stream"
        );
    }

    /// An identity whose key is made only once [`Self::make`] is called, as a
    /// Server's is when it first Serves, redeems an Invite or logs in at a
    /// Relay.
    struct MadeLater(std::sync::Mutex<Option<crate::pairing::IdentityMaterial>>);

    impl MadeLater {
        fn make(&self) -> String {
            let material = crate::pairing::IdentityMaterial::fresh();
            let fingerprint = material.fingerprint().to_hex();
            *self.0.lock().expect("the identity lock is not poisoned") = Some(material);
            fingerprint
        }
    }

    impl crate::pairing::Identity for MadeLater {
        fn material(
            &self,
        ) -> futures_util::future::BoxFuture<
            '_,
            std::result::Result<crate::pairing::IdentityMaterial, crate::pairing::PairingFailure>,
        > {
            let made = self
                .0
                .lock()
                .expect("the identity lock is not poisoned")
                .clone()
                .expect("a test asks for the key only once it is made");
            Box::pin(async move { Ok(made) })
        }

        fn fingerprint(&self) -> anyhow::Result<Option<String>> {
            Ok(self
                .0
                .lock()
                .expect("the identity lock is not poisoned")
                .as_ref()
                .map(|material| material.fingerprint().to_hex()))
        }
    }

    /// Whether `event` is the one an SSE stream names `name`.
    fn names(event: &Event, name: &str) -> bool {
        format!("{event:?}").contains(&format!("event: {name}\\n"))
    }

    #[tokio::test]
    async fn a_server_tells_its_own_key_once_it_has_made_one_and_again_once_replaced() {
        let (shutdown, _) = watch::channel(None);
        let (settings, _) = watch::channel(SettingsSnapshot::default());
        let model_catalog = ModelCatalogService::new(
            crate::provider::ProviderRegistry::new(Vec::new()),
            settings.subscribe(),
            CatalogMemory::none(),
        );
        let (relays, _) = watch::channel(RelayListing {
            instance: Uuid::new_v4(),
            revision: 0,
            relays: Vec::new(),
        });
        let (listener, _) = watch::channel(ListenerState::Off);
        let (invite, _) = watch::channel(crate::protocol::InviteStanding::default());
        let (offers, _) = watch::channel(crate::protocol::PairBackOffers::default());
        let (onboarded, _) = watch::channel(true);
        let updates = watch::channel(updates::dev_build_snapshot()).0;
        let (standing, _) = watch::channel(crate::protocol::IdentityStanding {
            review: Some([1; 32]),
            backing: crate::protocol::IdentityBacking::None,
            allow_software: None,
            release_build: false,
            blast_radius: crate::protocol::IdentityBlastRadius::default(),
            startup_serving_blocked: None,
            runtime_permanent_failure: None,
            record: None,
            upgrade_offer: None,
            software_consent: None,
        });
        let redeeming = tempfile::tempdir().expect("create the redeemer's directory");
        let identity = Arc::new(MadeLater(std::sync::Mutex::new(None)));
        let remotes = crate::pairing::Redeemer::new(
            redeeming.path(),
            crate::pairing::PairingProtocol::CURRENT,
            identity.clone(),
            crate::pairing::RedeemerTimings::default(),
        )
        .expect("a redeemer with no Remotes");
        let udp = watch::channel(crate::serving::UdpListenerState::Off).0;
        let advertise = watch::channel(false).0;
        let host = watch::channel(crate::serving::WslListenerState::Off).0;
        let (direct_addresses, _) =
            watch::channel(crate::serving::direct_addresses::DirectAddressSnapshot::Closed);
        let stream = event_stream(
            shutdown.subscribe(),
            settings.subscribe(),
            model_catalog,
            relays.subscribe(),
            ServingEvents {
                stretch: watch::channel(Default::default()).1,
                listener: listener.subscribe(),
                invite_listeners: InviteListeners {
                    udp: udp.subscribe(),
                    advertise: advertise.subscribe(),
                    host: host.subscribe(),
                },
                direct_addresses: direct_addresses.subscribe(),
                interactive: watch::channel(0).1,
                invite: invite.subscribe(),
                work: watch::channel(Vec::new()).1,
                offers: offers.subscribe(),
                remotes,
                peers: crate::serving::PeerListing::empty(),
                identity: standing.subscribe(),
            },
            LandingMemory::default(),
            OnboardingAndUpdates {
                onboarded: onboarded.subscribe(),
                updates: updates.subscribe(),
                wsl: watch::channel(test_wsl_snapshot()).1,
            },
        );
        pin_mut!(stream);
        let mut next = async || {
            stream
                .next()
                .await
                .expect("the stream stays open")
                .expect("lifecycle stream is infallible")
        };

        // Connected, Settings, Model Catalog, Relays, listener, direct
        // addresses, onboarded: with no key made, the Remotes follow at once,
        // and then what the Landing remembers, the Peers and how the identity key stands.
        let mut connect = Vec::new();
        for _ in 0..14 {
            connect.push(next().await);
        }
        assert!(
            !connect
                .iter()
                .any(|event| names(event, crate::protocol::OWN_KEY_EVENT)),
            "nothing is told of a key not yet made: {connect:?}"
        );
        assert!(
            names(&connect[5], SERVING_DIRECT_ADDRESSES_EVENT),
            "connect burst emits initial direct addresses: {connect:?}"
        );
        assert!(
            names(&connect[10], crate::protocol::REMOTES_EVENT),
            "{connect:?}"
        );
        assert!(names(&connect[11], LANDING_MEMORY_EVENT), "{connect:?}");
        assert!(
            names(&connect[12], crate::protocol::PEERS_EVENT),
            "{connect:?}"
        );
        assert!(
            names(&connect[13], crate::protocol::IDENTITY_STANDING_EVENT),
            "{connect:?}"
        );

        // Serving starts, which makes the key: the stream's next turn tells
        // it, ahead of the listener that woke it, and only once.
        let fingerprint = identity.make();
        listener.send_replace(ListenerState::Open {
            address: "127.0.0.1:9".parse().expect("an address"),
        });
        let told = next().await;
        assert!(names(&told, crate::protocol::OWN_KEY_EVENT), "{told:?}");
        assert!(format!("{told:?}").contains(&fingerprint), "{told:?}");
        assert!(names(&next().await, SERVING_LISTENER_EVENT));
        listener.send_replace(ListenerState::Off);
        assert!(names(&next().await, SERVING_LISTENER_EVENT));

        // Replacing the identity makes another key, and how the identity
        // stands moves with it: the stream's next turn tells the new key,
        // ahead of the standing that woke it, so a Client names its own
        // Server by the key it now has.
        let replaced = identity.make();
        assert_ne!(replaced, fingerprint);
        standing.send_modify(|standing| standing.release_build = true);
        let told = next().await;
        assert!(names(&told, crate::protocol::OWN_KEY_EVENT), "{told:?}");
        assert!(format!("{told:?}").contains(&replaced), "{told:?}");
        assert!(names(
            &next().await,
            crate::protocol::IDENTITY_STANDING_EVENT
        ));

        // Direct-address changes on the read-only monitor push
        // `serving_direct_addresses` even without any listener rebind, and
        // unchanged snapshots are suppressed.
        let new_ip: std::net::SocketAddr = "10.20.30.40:7443".parse().expect("valid addr");
        direct_addresses.send_replace(
            crate::serving::direct_addresses::DirectAddressSnapshot::Open {
                listener: "[::]:7443".parse().expect("valid listener"),
                addresses: vec![new_ip],
                last_error: None,
            },
        );
        let pushed = next().await;
        assert!(names(&pushed, SERVING_DIRECT_ADDRESSES_EVENT), "{pushed:?}");
        assert!(
            format!("{pushed:?}").contains("10.20.30.40:7443"),
            "{pushed:?}"
        );

        // Sending an identical direct-address snapshot is suppressed and does
        // not emit a duplicate event before the next real event.
        direct_addresses.send_replace(
            crate::serving::direct_addresses::DirectAddressSnapshot::Open {
                listener: "[::]:7443".parse().expect("valid listener"),
                addresses: vec![new_ip],
                last_error: None,
            },
        );
        listener.send_replace(ListenerState::Open {
            address: "127.0.0.1:9".parse().expect("an address"),
        });
        assert!(
            names(&next().await, SERVING_LISTENER_EVENT),
            "unchanged direct-address snapshot must be suppressed"
        );
    }

    #[tokio::test]
    async fn lifecycle_streams_receive_shutdown_intent_independently() {
        let (shutdown, _) = watch::channel(None);
        let (settings, _) = watch::channel(SettingsSnapshot::default());
        let model_catalog = ModelCatalogService::new(
            crate::provider::ProviderRegistry::new(Vec::new()),
            settings.subscribe(),
            CatalogMemory::none(),
        );
        let (relays, _) = watch::channel(RelayListing {
            instance: Uuid::new_v4(),
            revision: 0,
            relays: Vec::new(),
        });
        let (listener, _) = watch::channel(ListenerState::Off);
        let (invite, _) = watch::channel(crate::protocol::InviteStanding::default());
        let (offers, _) = watch::channel(crate::protocol::PairBackOffers::default());
        let (onboarded, _) = watch::channel(true);
        let (identity, _) = watch::channel(crate::protocol::IdentityStanding {
            review: Some([1; 32]),
            backing: crate::protocol::IdentityBacking::None,
            allow_software: None,
            release_build: false,
            blast_radius: crate::protocol::IdentityBlastRadius::default(),
            startup_serving_blocked: None,
            runtime_permanent_failure: None,
            record: None,
            upgrade_offer: None,
            software_consent: None,
        });
        let redeeming = tempfile::tempdir().expect("create the redeemer's directory");
        let remotes = crate::pairing::Redeemer::new(
            redeeming.path(),
            crate::pairing::PairingProtocol::CURRENT,
            Arc::new(crate::pairing::GivenIdentity(
                crate::pairing::IdentityMaterial::fresh(),
            )),
            crate::pairing::RedeemerTimings::default(),
        )
        .expect("a redeemer with no Remotes");
        let updates = watch::channel(updates::dev_build_snapshot()).0;
        let udp = watch::channel(crate::serving::UdpListenerState::Off).0;
        let advertise = watch::channel(false).0;
        let host = watch::channel(crate::serving::WslListenerState::Off).0;
        let (direct_addresses, _) =
            watch::channel(crate::serving::direct_addresses::DirectAddressSnapshot::Closed);
        let first = event_stream(
            shutdown.subscribe(),
            settings.subscribe(),
            model_catalog.clone(),
            relays.subscribe(),
            ServingEvents {
                stretch: watch::channel(Default::default()).1,
                listener: listener.subscribe(),
                invite_listeners: InviteListeners {
                    udp: udp.subscribe(),
                    advertise: advertise.subscribe(),
                    host: host.subscribe(),
                },
                direct_addresses: direct_addresses.subscribe(),
                interactive: watch::channel(0).1,
                invite: invite.subscribe(),
                work: watch::channel(Vec::new()).1,
                offers: offers.subscribe(),
                remotes: remotes.clone(),
                peers: crate::serving::PeerListing::empty(),
                identity: identity.subscribe(),
            },
            LandingMemory::default(),
            OnboardingAndUpdates {
                onboarded: onboarded.subscribe(),
                updates: updates.subscribe(),
                wsl: watch::channel(test_wsl_snapshot()).1,
            },
        );
        let second = event_stream(
            shutdown.subscribe(),
            settings.subscribe(),
            model_catalog,
            relays.subscribe(),
            ServingEvents {
                stretch: watch::channel(Default::default()).1,
                listener: listener.subscribe(),
                invite_listeners: InviteListeners {
                    udp: udp.subscribe(),
                    advertise: advertise.subscribe(),
                    host: host.subscribe(),
                },
                direct_addresses: direct_addresses.subscribe(),
                interactive: watch::channel(0).1,
                invite: invite.subscribe(),
                work: watch::channel(Vec::new()).1,
                offers: offers.subscribe(),
                remotes: remotes.clone(),
                peers: crate::serving::PeerListing::empty(),
                identity: identity.subscribe(),
            },
            LandingMemory::default(),
            OnboardingAndUpdates {
                onboarded: onboarded.subscribe(),
                updates: updates.subscribe(),
                wsl: watch::channel(test_wsl_snapshot()).1,
            },
        );
        pin_mut!(first);
        pin_mut!(second);

        assert!(
            first.next().await.is_some(),
            "first connected comment arrives"
        );
        assert!(
            first.next().await.is_some(),
            "first settings snapshot arrives"
        );
        assert!(first.next().await.is_some(), "first Model Catalog arrives");
        assert!(first.next().await.is_some(), "first Relays arrive");
        assert!(first.next().await.is_some(), "first listener state arrives");
        assert!(
            first.next().await.is_some(),
            "first direct addresses snapshot arrives"
        );
        for _ in 0..3 {
            assert!(first.next().await.is_some());
        }
        assert!(
            first.next().await.is_some(),
            "whether the Server has been onboarded arrives first"
        );
        assert!(
            first.next().await.is_some(),
            "the first is told the Server's own key"
        );
        assert!(first.next().await.is_some(), "first Remotes arrive");
        assert!(
            first.next().await.is_some(),
            "what the Landing remembers arrives first"
        );
        assert!(first.next().await.is_some(), "first Peers arrive");
        assert!(
            first.next().await.is_some(),
            "how the identity key stands arrives first"
        );
        assert!(
            second.next().await.is_some(),
            "second connected comment arrives"
        );
        assert!(
            second.next().await.is_some(),
            "second settings snapshot arrives"
        );
        assert!(
            second.next().await.is_some(),
            "second Model Catalog arrives"
        );
        assert!(second.next().await.is_some(), "second Relays arrive");
        assert!(
            second.next().await.is_some(),
            "second listener state arrives"
        );
        assert!(
            second.next().await.is_some(),
            "second direct addresses snapshot arrives"
        );
        for _ in 0..3 {
            assert!(second.next().await.is_some());
        }
        assert!(
            second.next().await.is_some(),
            "whether the Server has been onboarded arrives second"
        );
        assert!(
            second.next().await.is_some(),
            "the second is told the Server's own key"
        );
        assert!(second.next().await.is_some(), "second Remotes arrive");
        assert!(
            second.next().await.is_some(),
            "what the Landing remembers arrives second"
        );
        assert!(second.next().await.is_some(), "second Peers arrive");
        assert!(
            second.next().await.is_some(),
            "how the identity key stands arrives second"
        );

        let intent = ServerShutdown {
            instance_id: Uuid::new_v4(),
            reason: ShutdownReason::Manual,
        };
        shutdown.send_replace(Some(intent.clone()));
        let _ = first
            .next()
            .await
            .expect("first subscriber receives shutdown")
            .expect("lifecycle stream is infallible");
        let _ = second
            .next()
            .await
            .expect("second subscriber receives shutdown")
            .expect("lifecycle stream is infallible");
        assert!(first.next().await.is_none());
        assert!(second.next().await.is_none());
    }

    /// A Server given a machine to look at offers what is installed there
    /// once it has started, disabled, and runs none of it.
    #[tokio::test]
    async fn a_server_offers_the_acp_providers_installed_on_its_machine_once_started() {
        let state_dir = tempfile::tempdir().expect("create state directory");
        let home = tempfile::tempdir().expect("create a home");
        let bin = home.path().join(".opencode").join("bin");
        fs::create_dir_all(&bin).expect("create an installer's directory");
        let marker = home.path().join("ran");
        // A program that records it ran, were it ever run.
        #[cfg(windows)]
        fs::write(
            bin.join("opencode.cmd"),
            format!("@echo off\r\ntype nul > \"{}\"\r\n", marker.display()),
        )
        .expect("install opencode");
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let opencode = bin.join("opencode");
            fs::write(
                &opencode,
                format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
            )
            .expect("install opencode");
            fs::set_permissions(&opencode, fs::Permissions::from_mode(0o755))
                .expect("make opencode executable");
        }
        let machine = crate::provider::detection::Machine::bare(
            crate::provider::detection::Platform::CURRENT,
        )
        .with_home(home.path());
        let registry = ProviderRegistry::new(Vec::new());
        let mut hosted = registry.subscribe();

        let server = start(
            ServerConfig::new(state_dir.path(), "detects")
                .expect("configure server")
                .with_home_dir(home.path()),
            registry.clone(),
            ServerTimings::default(),
            Arc::new(crate::source_control::GitSourceControl::default()),
            Some(machine),
        )
        .await
        .expect("start the server");

        let opencode = crate::protocol::ProviderId::new("opencode");
        tokio::time::timeout(
            Duration::from_secs(10),
            hosted.wait_for(|hosted| hosted.get(&opencode).is_some()),
        )
        .await
        .expect("opencode is offered once the Server starts")
        .expect("the registry lives");
        let runtime = registry.runtime(&opencode).expect("opencode is hosted");
        assert_eq!(
            runtime.source(),
            crate::protocol::ProviderSource::AutoDetected
        );
        assert!(!runtime.is_enabled(&crate::protocol::EffectiveSettings::default()));
        server.shutdown().await.expect("shut down the server");
        assert!(!marker.exists(), "finding a program never runs it");
    }

    /// Regression test for #1035: when `ServerTimings::wsl_transport` is `None`
    /// (the production code path), `ServingController` and `Redeemer`/`WayDialer`
    /// must share the same `WslTransport` instance so `rebind_wsl_vm_id` updates
    /// outbound `Way::Wsl` dialling as well as the Windows listener.
    #[tokio::test]
    async fn rebind_wsl_vm_id_updates_shared_transport_for_redeemer_by_default() {
        let state_dir = tempfile::tempdir().expect("create state directory");
        let data_dir = tempfile::tempdir().expect("create data directory");
        let server = start(
            ServerConfig::new(state_dir.path(), "wsl-shared-transport")
                .expect("configure server")
                .with_data_dir(data_dir.path()),
            ProviderRegistry::new(Vec::new()),
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            },
            Arc::new(crate::source_control::GitSourceControl::default()),
            None,
        )
        .await
        .expect("start the server");

        assert!(
            Arc::ptr_eq(
                server.serving.wsl_transport(),
                server.serving.redeemer().wsl_transport(),
            ),
            "ServingController and Redeemer must share one WslTransport instance"
        );

        let vm_id = crate::pairing::VmId(Uuid::new_v4());
        server
            .rebind_wsl_vm_id(Some(vm_id))
            .await
            .expect("rebind WSL VmId");
        #[cfg(windows)]
        assert_eq!(
            server.serving.redeemer().wsl_transport().current_vm_id(),
            Some(vm_id),
            "rebind_wsl_vm_id must propagate to Redeemer's WslTransport on Windows"
        );
        server.rebind_wsl_vm_id(None).await.expect("clear WSL VmId");
        #[cfg(windows)]
        assert_eq!(
            server.serving.redeemer().wsl_transport().current_vm_id(),
            None
        );

        server.shutdown().await.expect("shut down the server");
    }

    /// The route to this Server's own Remotes judges who asks for itself,
    /// whatever the Serving listener lets through: a local Client alone is
    /// carried on, and a Peer is refused though the listener vouches for it
    /// (ADR-0105).
    #[tokio::test]
    async fn the_route_to_a_remote_is_a_local_clients_alone() {
        let state_dir = tempfile::tempdir().expect("create state directory");
        let data_dir = tempfile::tempdir().expect("create data directory");
        let server = start(
            ServerConfig::new(state_dir.path(), "own-remotes")
                .expect("configure server")
                .with_data_dir(data_dir.path()),
            ProviderRegistry::new(Vec::new()),
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            },
            Arc::new(crate::source_control::GitSourceControl::default()),
            None,
        )
        .await
        .expect("start the server");
        let descriptor = server.descriptor().clone();
        let http = crate::runtime::loopback_http_client();
        let ask = || {
            http.get(format!(
                "{}/v1/remotes/attic/v1/sessions",
                descriptor.base_url
            ))
        };
        let peer = crate::pairing::ForwardedPeer {
            fingerprint: "ab".repeat(32),
            name: "laptop".to_owned(),
            grant: crate::protocol::PeerGrantPreset::Full.grant(),
        };
        let mut vouched = HeaderMap::new();
        server.serving.vouch_for(&peer, &mut vouched);

        let unauthenticated = ask().send().await.expect("ask with no token");
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let vouched_alone = ask()
            .headers(vouched.clone())
            .send()
            .await
            .expect("ask vouched for, with no token");
        assert_eq!(vouched_alone.status(), StatusCode::UNAUTHORIZED);

        let forged = ask()
            .bearer_auth(&descriptor.token)
            .header(crate::pairing::FORWARDED_PEER_HEADER, peer.header())
            .send()
            .await
            .expect("ask naming a Peer nothing vouches for");
        assert_eq!(forged.status(), StatusCode::BAD_REQUEST);

        let carried = ask()
            .bearer_auth(&descriptor.token)
            .headers(vouched.clone())
            .send()
            .await
            .expect("ask as the Serving listener carries a Peer's request");
        assert_eq!(carried.status(), StatusCode::FORBIDDEN);

        let client = ask()
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("ask as a local Client");
        assert_eq!(client.status(), StatusCode::NOT_FOUND);
        let client: crate::protocol::SessionError =
            client.json().await.expect("decode the refusal");
        assert_eq!(
            client.code,
            SessionErrorCode::RemoteNotFound,
            "a Client is let through to the Remote it names, there being none"
        );

        server.shutdown().await.expect("shut down the server");
    }

    /// The Provider going by this id, whose Sessions never come up.
    struct NeverStarting(&'static str);

    impl ProviderRuntime for NeverStarting {
        fn provider_id(&self) -> crate::protocol::ProviderId {
            crate::protocol::ProviderId::new(self.0)
        }

        fn display_name(&self) -> &str {
            self.0
        }

        fn is_enabled(&self, _settings: &crate::protocol::EffectiveSettings) -> bool {
            true
        }

        fn list_models(
            &self,
        ) -> crate::provider::ProviderFuture<'_, crate::provider::ProviderModelDiscovery> {
            Box::pin(async { Ok(crate::provider::ProviderModelDiscovery::new(Vec::new())) })
        }

        fn start_session(
            &self,
            _request: crate::provider::ProviderSessionRequest,
        ) -> crate::provider::ProviderFuture<'_, crate::provider::ProviderSessionConnection>
        {
            Box::pin(std::future::pending())
        }

        fn run_errand(
            &self,
            _errand: crate::provider::ProviderErrand,
        ) -> crate::provider::ErrandFuture<'_> {
            Box::pin(std::future::pending())
        }

        fn errand_selection(&self) -> Option<crate::protocol::AgentSelection> {
            None
        }

        fn shutdown(&self) -> crate::provider::ProviderFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    /// A spawn let through as its Peer's Agents might still act, and made after
    /// they might not, is undone: what the Peer owned here had been let go of by
    /// then, and nothing else would come for it (ADR-0106).
    #[tokio::test]
    async fn a_spawn_under_way_as_its_peers_agents_are_stopped_acting_leaves_nothing() {
        use crate::{
            pairing::ForwardedPeer,
            protocol::{
                AgentSelection, ModelId, PeerCapability, PeerGrantPreset, ProviderId,
                SpawnBrokeredSubagentRequest,
            },
        };

        let state_dir = tempfile::tempdir().expect("create state directory");
        let data_dir = tempfile::tempdir().expect("create data directory");
        let workspace = tempfile::tempdir().expect("create a Workspace");
        let server = start(
            ServerConfig::new(state_dir.path(), "late-spawn")
                .expect("configure server")
                .with_data_dir(data_dir.path()),
            ProviderRegistry::new(vec![Arc::new(NeverStarting("never-starting"))]),
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            },
            Arc::new(crate::source_control::GitSourceControl::default()),
            None,
        )
        .await
        .expect("start the server");
        let descriptor = server.descriptor().clone();
        let http = crate::runtime::loopback_http_client();

        // Vouched for as it was when the listener let it through; this Server
        // lets no Peer's Agents act by the time it is asked.
        let mut vouched = HeaderMap::new();
        server.serving.vouch_for(
            &ForwardedPeer {
                fingerprint: "ab".repeat(32),
                name: "laptop".to_owned(),
                grant: PeerGrantPreset::Full.grant(),
            },
            &mut vouched,
        );
        let session_id = SessionId::new();
        let parent = SessionId::new();
        let refused = http
            .post(format!("{}/v1/brokered-subagents", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .headers(vouched)
            .json(&SpawnBrokeredSubagentRequest {
                session_id,
                parent_session_id: parent,
                root_session_id: parent,
                delegator_name: None,
                ancestor_depth: 1,
                origin_max_depth: 4,
                origin_max_concurrent: 4,
                spawner_forge: crate::protocol::SpawnerForgeReach::default(),
                selection: AgentSelection {
                    provider: ProviderId::new("never-starting"),
                    model: ModelId::new("any"),
                    options: Vec::new(),
                },
                name: "Researcher".to_owned(),
                description: "Map the seams".to_owned(),
                delegation: "Map the seams of the storage layer.".to_owned(),
                directory: workspace.path().to_string_lossy().into_owned(),
                worktree: None,
                spawner_posture: None,
            })
            .send()
            .await
            .expect("ask as the Serving listener carries a Peer's request");
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let refused: crate::protocol::SessionError =
            refused.json().await.expect("decode the refusal");
        assert_eq!(refused.code, SessionErrorCode::PeerCapabilityRequired);
        assert_eq!(
            refused.required_capability,
            Some(PeerCapability::AgentsRemote)
        );
        let left = http
            .get(format!("{}/v1/sessions/{session_id}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("read what was spawned");
        assert_eq!(left.status(), StatusCode::NOT_FOUND, "nothing is left");

        server.shutdown().await.expect("shut down the server");
    }

    /// A request the Serving listener let through, stamped with what its Peer
    /// held then, and reaching the Sessions once the Peer's ceiling is lower,
    /// is judged by the lower one: what was stamped says who asks, and not
    /// how far it may go (ADR-0107).
    #[tokio::test]
    async fn a_request_let_through_before_its_peers_ceiling_was_lowered_is_held_to_the_lower_one() {
        use crate::{
            pairing::ForwardedPeer,
            protocol::{
                AgentSelection, ApprovalPosture, ClaudePermissionMode, ModelId, PeerGrantPreset,
                PostureCeiling, ProviderId, SessionSnapshot, UpdatePeerRequest,
            },
        };
        use ClaudePermissionMode::{BypassPermissions, DontAsk};

        let state_dir = tempfile::tempdir().expect("create state directory");
        let data_dir = tempfile::tempdir().expect("create data directory");
        let workspace = tempfile::tempdir().expect("create a Workspace");
        let peer = ForwardedPeer {
            fingerprint: "ab".repeat(32),
            name: "laptop".to_owned(),
            grant: PeerGrantPreset::Full.grant(),
        };
        let config = ServerConfig::new(state_dir.path(), "late-ceiling")
            .expect("configure server")
            .with_data_dir(data_dir.path());
        std::fs::create_dir_all(config.data_dir()).expect("create the Server's data directory");
        std::fs::write(
            config.data_dir().join("peers.json"),
            serde_json::json!([{
                "id": peer.fingerprint,
                "pin": peer.fingerprint,
                "name": peer.name,
                "capabilities": peer.grant.capabilities(),
                "posture_ceiling": "unrestricted",
            }])
            .to_string(),
        )
        .expect("write the Peers");
        let server = start(
            config,
            ProviderRegistry::new(vec![Arc::new(NeverStarting("claude"))]),
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            },
            Arc::new(crate::source_control::GitSourceControl::default()),
            None,
        )
        .await
        .expect("start the server");
        let descriptor = server.descriptor().clone();
        let http = crate::runtime::loopback_http_client();
        let mut vouched = HeaderMap::new();
        server.serving.vouch_for(&peer, &mut vouched);
        let ask = |path: String, body: serde_json::Value| {
            http.post(format!("{}{path}", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .headers(vouched.clone())
                .json(&body)
                .send()
        };
        let bypass = ApprovalPosture::Claude {
            permission_mode: BypassPermissions,
        };
        let selection = AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("any"),
            options: Vec::new(),
        };
        let prompt = || {
            serde_json::json!({
                "id": crate::protocol::PromptId::new(),
                "text": "Look around.",
                "skill_invocations": [],
                "attachments": [],
            })
        };
        let begin = || {
            serde_json::json!({
                "agent_selection": selection,
                "execution_directory": { "path": workspace.path() },
                "prompt": prompt(),
                "approval_posture": bypass,
            })
        };

        let begun = ask("/v1/sessions".to_owned(), begin())
            .await
            .expect("ask as the Serving listener carries it");
        assert_eq!(begun.status(), StatusCode::CREATED);
        let begun: SessionSnapshot = begun.json().await.expect("decode the Session");

        let edited = http
            .patch(format!(
                "{}/v1/pairing/peers/{}",
                descriptor.base_url, peer.fingerprint
            ))
            .bearer_auth(&descriptor.token)
            .json(&UpdatePeerRequest::reaching(PostureCeiling::Contained))
            .send()
            .await
            .expect("edit the Grant");
        assert_eq!(edited.status(), StatusCode::OK);

        let session = format!("/v1/sessions/{}", begun.session.id);
        for (path, body) in [
            ("/v1/sessions".to_owned(), begin()),
            (
                format!("{session}/prompts"),
                serde_json::json!({ "prompt": prompt(), "delivery": "queue" }),
            ),
            (
                format!("{session}/approval-posture"),
                serde_json::json!({ "posture": bypass }),
            ),
        ] {
            let refused = ask(path.clone(), body).await.expect("ask as before");
            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{path}");
            let refused: SessionError = refused.json().await.expect("decode the refusal");
            assert_eq!(refused.code, SessionErrorCode::PeerPostureCeilingExceeded);
            assert_eq!(refused.posture_ceiling, Some(PostureCeiling::Contained));
        }

        let (subagent, parent) = (SessionId::new(), SessionId::new());
        let spawned = ask(
            "/v1/brokered-subagents".to_owned(),
            serde_json::json!({
                "session_id": subagent,
                "parent_session_id": parent,
                "root_session_id": parent,
                "ancestor_depth": 1,
                "origin_max_depth": 4,
                "origin_max_concurrent": 4,
                "selection": selection,
                "name": "Researcher",
                "description": "Map the seams",
                "delegation": "Map the seams of the storage layer.",
                "directory": workspace.path(),
                "spawner_posture": { "value": bypass, "pinned": false },
            }),
        )
        .await
        .expect("ask as before");
        assert_eq!(spawned.status(), StatusCode::OK);
        let held = http
            .get(format!("{}/v1/sessions/{subagent}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("read the Subagent")
            .json::<SessionSnapshot>()
            .await
            .expect("decode the Subagent")
            .session
            .approval_posture
            .expect("it holds a posture");
        assert_eq!(
            held.value,
            ApprovalPosture::Claude {
                permission_mode: DontAsk
            }
        );
        assert!(held.clamped);
        server.shutdown().await.expect("shut down the server");
    }

    fn test_wsl_snapshot() -> crate::protocol::wsl::WslSnapshot {
        crate::protocol::wsl::WslSnapshot {
            supported: false,
            channel: "test".to_owned(),
            windows_version: env!("CARGO_PKG_VERSION").to_owned(),
            release_build: false,
            host: crate::protocol::wsl::WslHostState::Unsupported,
            distros: Vec::new(),
        }
    }

    /// A Peer that may not read GitHub here is told nothing GitHub holds, by
    /// any way it asks (ADR-0114): it begins no Session from an issue or on a
    /// pull request, which reads each with this Server's sign-in; and what a
    /// Session links, or a Worktree's branch has, it is told without anything
    /// read of GitHub, while one that may is told all of it.
    #[tokio::test]
    async fn a_peer_that_may_not_read_github_is_told_nothing_github_said() {
        use crate::{
            pairing::ForwardedPeer,
            protocol::{
                AgentSelection, ForgeKind, ModelId, PeerCapability, PeerGrant, PostureCeiling,
                ProviderId, PullRequestChecksState, PullRequestLinkSource, PullRequestMergeability,
                PullRequestRef, PullRequestReviewDecision, PullRequestSnapshot, PullRequestState,
                SessionPullRequestLink, SessionSnapshot, SessionTimestamp,
            },
        };
        use PeerCapability::{ForgeRead, SessionsOperate, SessionsRead};

        let state_dir = tempfile::tempdir().expect("create state directory");
        let data_dir = tempfile::tempdir().expect("create data directory");
        let workspace = tempfile::tempdir().expect("create a Workspace");
        let peer = |fingerprint: &str, capabilities: &[PeerCapability]| ForwardedPeer {
            fingerprint: fingerprint.repeat(32),
            name: fingerprint.to_owned(),
            grant: PeerGrant::new(capabilities.iter().copied(), PostureCeiling::Unrestricted),
        };
        let blind = peer("ab", &[SessionsRead, SessionsOperate]);
        let sighted = peer("cd", &[SessionsRead, SessionsOperate, ForgeRead]);
        let config = ServerConfig::new(state_dir.path(), "forge-withheld")
            .expect("configure server")
            .with_data_dir(data_dir.path());
        std::fs::create_dir_all(config.data_dir()).expect("create the Server's data directory");
        let stored = |peer: &ForwardedPeer| {
            serde_json::json!({
                "id": peer.fingerprint,
                "pin": peer.fingerprint,
                "name": peer.name,
                "capabilities": peer.grant.capabilities(),
                "posture_ceiling": "unrestricted",
            })
        };
        std::fs::write(
            config.data_dir().join("peers.json"),
            serde_json::json!([stored(&blind), stored(&sighted)]).to_string(),
        )
        .expect("write the Peers");
        let server = start(
            config,
            ProviderRegistry::new(vec![Arc::new(NeverStarting("claude"))]),
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            },
            Arc::new(crate::source_control::GitSourceControl::default()),
            None,
        )
        .await
        .expect("start the server");
        let descriptor = server.descriptor().clone();
        let http = crate::runtime::loopback_http_client();
        let vouched = |peer: &ForwardedPeer| {
            let mut vouched = HeaderMap::new();
            server.serving.vouch_for(peer, &mut vouched);
            vouched
        };
        let begin = |links: serde_json::Value| {
            let mut begun = serde_json::json!({
                "agent_selection": AgentSelection {
                    provider: ProviderId::new("claude"),
                    model: ModelId::new("any"),
                    options: Vec::new(),
                },
                "execution_directory": { "path": workspace.path() },
                "prompt": {
                    "id": crate::protocol::PromptId::new(),
                    "text": "Look around.",
                    "skill_invocations": [],
                    "attachments": [],
                },
            });
            begun
                .as_object_mut()
                .unwrap()
                .extend(links.as_object().unwrap().clone());
            begun
        };
        let pull_request = PullRequestRef {
            forge: ForgeKind::GitHub,
            host: "github.com".into(),
            repository: "acme/widget".into(),
            number: 7,
        };

        for links in [
            serde_json::json!({ "linked_issues": [{
                "issue": {
                    "tracker": "github", "host": "github.com", "scope": "acme/widget",
                    "key": "8",
                },
            }] }),
            serde_json::json!({ "linked_pull_requests": [{
                "pull_request": pull_request,
                "source": "checkout",
                "linked_at": 1,
            }] }),
        ] {
            let refused = http
                .post(format!("{}/v1/sessions", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .headers(vouched(&blind))
                .json(&begin(links.clone()))
                .send()
                .await
                .expect("ask as the Serving listener carries it");
            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{links}");
            let refused: SessionError = refused.json().await.expect("decode the refusal");
            assert_eq!(refused.required_capability, Some(ForgeRead), "{links}");
        }

        // A Session of the user's here, linking a pull request read of GitHub
        // and an issue its tracker titled.
        let begun = http
            .post(format!("{}/v1/sessions", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&begin(serde_json::json!({})))
            .send()
            .await
            .expect("begin as the user");
        assert_eq!(begun.status(), StatusCode::CREATED);
        let session_id = begun
            .json::<SessionSnapshot>()
            .await
            .expect("decode the Session")
            .session
            .id;
        // Each following the catalog as the link lands.
        let follow = |peer: &ForwardedPeer| {
            http.get(format!("{}/v1/session-events", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .headers(vouched(peer))
                .send()
        };
        let mut blind_follows = follow(&blind).await.expect("follow the catalog");
        let mut sighted_follows = follow(&sighted).await.expect("follow the catalog");
        let sessions = server.operations().sessions();
        sessions
            .link_pull_request(
                session_id,
                SessionPullRequestLink {
                    pull_request: pull_request.clone(),
                    url: Some(pull_request.page()),
                    source: PullRequestLinkSource::Manual,
                    linked_at: SessionTimestamp(1),
                    snapshot: Some(PullRequestSnapshot {
                        state: PullRequestState::Open,
                        is_draft: false,
                        title: "Rotate the vault key".to_owned(),
                        head_branch: "fix".to_owned(),
                        base_branch: "main".to_owned(),
                        author: Some("octocat".to_owned()),
                        checks_state: PullRequestChecksState::Failure,
                        review_decision: PullRequestReviewDecision::None,
                        mergeability: PullRequestMergeability::Mergeable,
                        additions: 1,
                        deletions: 1,
                        changed_files: 1,
                        updated_at: SessionTimestamp(1),
                        synced_at: SessionTimestamp(1),
                    }),
                    watch: None,
                },
            )
            .expect("link the pull request");

        async fn told_of_the_link(follows: &mut reqwest::Response) -> String {
            let mut told = String::new();
            tokio::time::timeout(Duration::from_secs(10), async {
                while !told.contains("linked_pull_requests_changed") {
                    let chunk = follows
                        .chunk()
                        .await
                        .expect("the catalog goes on")
                        .expect("the catalog goes on");
                    told.push_str(&String::from_utf8_lossy(&chunk));
                }
                // The rest of that event.
                while !told.ends_with("\n\n") {
                    let chunk = follows.chunk().await.unwrap().unwrap();
                    told.push_str(&String::from_utf8_lossy(&chunk));
                }
            })
            .await
            .expect("the link is told in time");
            told
        }
        let blind_told = told_of_the_link(&mut blind_follows).await;
        assert!(blind_told.contains("acme/widget"), "{blind_told}");
        assert!(!blind_told.contains("Rotate the vault key"), "{blind_told}");
        let sighted_told = told_of_the_link(&mut sighted_follows).await;
        assert!(
            sighted_told.contains("Rotate the vault key"),
            "{sighted_told}"
        );

        let read = |peer: ForwardedPeer, path: String| {
            let http = http.clone();
            let base = descriptor.base_url.clone();
            let token = descriptor.token.clone();
            let headers = vouched(&peer);
            async move {
                http.get(format!("{base}{path}"))
                    .bearer_auth(token)
                    .headers(headers)
                    .send()
                    .await
                    .expect("read as the Serving listener carries it")
                    .text()
                    .await
                    .expect("read the answer")
            }
        };
        // A Worktree's branch, whose pull request a read of GitHub left known.
        let git = |arguments: &[&str]| {
            let ran = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false"])
                .args(arguments)
                .current_dir(workspace.path())
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .expect("run git");
            assert!(ran.status.success(), "{ran:?}");
        };
        git(&["init", "--quiet", "--initial-branch=fix"]);
        git(&["commit", "--quiet", "--allow-empty", "-m", "first"]);
        let status_of = |peer: Option<ForwardedPeer>| {
            let http = http.clone();
            let base = descriptor.base_url.clone();
            let token = descriptor.token.clone();
            let headers = peer.as_ref().map(vouched).unwrap_or_default();
            let directory = workspace.path().to_owned();
            async move {
                let answer = http
                    .post(format!("{base}/v1/git/working-tree-status"))
                    .bearer_auth(token)
                    .headers(headers)
                    .json(&serde_json::json!({ "directory": directory }))
                    .send()
                    .await
                    .expect("ask the Worktree's status");
                assert_eq!(answer.status(), StatusCode::OK);
                answer
                    .json::<crate::protocol::WorkingTreeStatus>()
                    .await
                    .expect("decode the status")
            }
        };
        let standing = status_of(None).await;
        let key = crate::forge::branch_status::BranchKey::new(&standing.repository_id, "fix");
        let snapshot = sessions.snapshot(session_id).unwrap().linked_pull_requests[0]
            .snapshot
            .clone()
            .unwrap();
        server.pull_requests.branches.record_read(
            &key,
            Some(crate::protocol::BranchPullRequest {
                pull_request: pull_request.clone(),
                url: pull_request.page(),
                head_sha: "0".repeat(40),
                snapshot,
            }),
        );
        assert!(
            status_of(Some(sighted.clone()))
                .await
                .pull_request
                .is_some()
        );
        let blind_status = status_of(Some(blind.clone())).await;
        assert!(blind_status.pull_request.is_none(), "{blind_status:?}");
        assert!(!blind_status.shipped_by_merged_pr);

        for path in [
            format!("/v1/sessions/{session_id}"),
            format!("/v1/sessions/{session_id}/with-summary"),
            "/v1/sessions".to_owned(),
        ] {
            let told = read(blind.clone(), path.clone()).await;
            assert!(
                told.contains("acme/widget"),
                "the link stands: {path}: {told}"
            );
            assert!(!told.contains("Rotate the vault key"), "{path}: {told}");
            assert!(!told.contains("octocat"), "{path}: {told}");
            let told = read(sighted.clone(), path.clone()).await;
            assert!(told.contains("Rotate the vault key"), "{path}: {told}");
        }
        server.shutdown().await.expect("stop the server");
    }
}
