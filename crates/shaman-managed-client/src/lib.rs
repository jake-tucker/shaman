//! Finding, starting and keeping a machine's own Server, and the managed
//! Client that reads and commands it over loopback: what the TUI, a Keeper
//! and the desktop app all reach a local Server through. It names no
//! terminal and no window. Its [`temporary`] module says which folders hold
//! what does not last, for the paths `shaman server install` registers and
//! the desktop app runs from.

use std::{
    ffi::OsString,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};

use shaman_protocol as protocol;

use crate::{
    channel::{ChannelName, RuntimeConfig},
    protocol::{
        AdmitPromptRequest, AgentSelection, AttachmentDescriptor, AttachmentId,
        CreateSessionRequest, Health, InterruptOutcome, InvitePreview, IssueInviteRequest,
        IssuedInvite, LifecycleState, ModelCatalog, MoveOutcome, MoveSessionRequest, Origin, Peer,
        PrepareInviteRequest, PreparedInvite, Prompt, PromptId, RedeemInviteRequest, Relay,
        RelayListing, RelayLogin, RelayMachines, RelayRemoval, Remote, RemoteHealth, RemoteRemoval,
        ResolveWorkspaceRequest, RuntimeDescriptor, SessionApprovalPosture, SessionId,
        SessionListItem, SessionSnapshot, SessionSummary, SettingMutation, SettingsSnapshot,
        ShutdownReason, SkillCatalog, SkillCatalogRequest, UpdateAgentSelectionRequest,
        UpdateApprovalPostureRequest, ViewSessionRequest, WorkspaceId, WorkspaceListing,
    },
};

mod administration;
pub mod apply_helper;
pub mod build_identity;
pub mod channel;
mod event_stream;
mod handover;
mod keeper;
mod launcher;
mod lifecycle;
mod loopback;
mod provider_refusal;
mod recovery;
pub mod temporary;
pub mod update_leftovers;

pub use administration::{
    Administration, InteractiveDesktopStream, InteractiveLaptopStream, LocalConnectivityEvent,
    LocalConnectivityStream,
};
pub use handover::{LaunchedServer, ReplacementStop, ask_replacement_stop, launch_server};
pub use keeper::{
    KeeperTimings, WSL_KEEP_MANUAL_STOP_EXIT_CODE, WslKeepOutcome, keep_server, keep_wsl_server,
};
#[doc(hidden)]
pub use launcher::launch_detached;
pub use launcher::{ConnectStage, RestartStage, StartupError, StartupFailure, StoppedDuringLaunch};
pub use provider_refusal::{ProviderRefusal, ProviderRefusalKind};
pub use shaman_client::{
    NotReached, Parking, PayloadTooLarge, RecoveryBackoff, SESSION_EVENT_CAPACITY,
    SessionCatalogEvent, SessionCommandTimings, SessionCommands, SessionStreamError,
    SessionSubscription, SubagentTreeSubscription,
};
// What the managed Client hands a Client is the model's input, which the model defines beneath anything that finds a
// Server (ADR-0084); it is named here too, where a Client has always found it.
pub use shaman_client_model::{
    another_release::AnotherRelease,
    events::{ManagedEvent, RecoveryFailure, RecoveryStatus, SessionEvent, SubagentTreeEvent},
    session::SessionProjection,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest a client waits on an update's apply helper it sees at work
/// once its Server was stopped for it: the helper's own budgets, as the
/// updater's defaults give them (ADR-0100) — 30 s for the Server it replaces
/// to stop, 60 s for the new one to be ready, and as long again to stop that
/// one and start the old one where it rolls back.
const APPLY_WAIT: Duration = Duration::from_secs(30 + 60 + 30 + 60);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const INITIAL_RECOVERY_BACKOFF: Duration = Duration::from_millis(50);
const MAX_RECOVERY_BACKOFF: Duration = Duration::from_secs(5);
const ATTACHMENT_FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Future answered by a [`ServerEnvironmentSource`].
pub type ServerEnvironmentFuture = Pin<Box<dyn Future<Output = Vec<(OsString, OsString)>> + Send>>;

/// A source of environment variables laid over this process's own environment
/// before launching a Server: asked afresh before each launch or replacement,
/// and never when attaching to a Server already running. By default a client
/// holds none; the desktop app supplies one on macOS and Linux to read the
/// user's shell environment, while the TUI and a Keeper never set it.
pub trait ServerEnvironmentSource: Send + Sync {
    /// Reads the environment overlay for a Server that is about to be launched.
    fn read(&self) -> ServerEnvironmentFuture;
}

#[derive(Clone)]
struct EnvSource(Arc<dyn ServerEnvironmentSource>);

impl std::fmt::Debug for EnvSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ServerEnvironmentSource(..)")
    }
}

#[derive(Clone, Debug)]
pub struct ManagedClientConfig {
    app: bool,
    runtime: RuntimeConfig,
    server_executable: PathBuf,
    server_environment: Vec<(OsString, OsString)>,
    server_environment_source: Option<EnvSource>,
    startup_timeout: Duration,
    /// How long, at most, waiting for a Server goes on past
    /// [`Self::with_startup_timeout`] while an update's helper is at work.
    apply_wait: Duration,
    stop_timeout: Duration,
    health_check_timeout: Duration,
    initial_readiness_interval: Duration,
    max_readiness_interval: Duration,
    initial_recovery_backoff: Duration,
    max_recovery_backoff: Duration,
    attachment_fetch_timeout: Duration,
    session_silence_timeout: Duration,
    /// How long a server this client launches waits for the channel's
    /// election lock, where a test holds one in its election.
    election_handoff: Option<Duration>,
    /// Whether a server this client launches starts from an empty
    /// environment rather than this process's, as one an update hands over to
    /// does, given exactly the environment of the Server it replaces.
    clears_server_environment: bool,
    /// When set, a ready Server whose `instance_id` matches this value is
    /// replaced on connect even if its build identity already matches.
    replace_instance_id: Option<uuid::Uuid>,
}

impl ManagedClientConfig {
    /// Keep improving live pairing connections for this app's lifetime,
    /// including after reconnecting to a replacement server.
    pub fn for_app(mut self) -> Self {
        self.app = true;
        self
    }

    pub fn new(state_base_dir: impl AsRef<Path>, channel: impl ChannelName) -> Result<Self> {
        Ok(Self {
            app: false,
            runtime: RuntimeConfig::new(state_base_dir, channel)?,
            server_executable: std::env::current_exe().context("find current Shaman executable")?,
            server_environment: Vec::new(),
            server_environment_source: None,
            startup_timeout: STARTUP_TIMEOUT,
            apply_wait: APPLY_WAIT,
            stop_timeout: STOP_TIMEOUT,
            health_check_timeout: HEALTH_CHECK_TIMEOUT,
            initial_readiness_interval: Duration::from_millis(5),
            max_readiness_interval: Duration::from_millis(50),
            initial_recovery_backoff: INITIAL_RECOVERY_BACKOFF,
            max_recovery_backoff: MAX_RECOVERY_BACKOFF,
            attachment_fetch_timeout: ATTACHMENT_FETCH_TIMEOUT,
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            election_handoff: None,
            clears_server_environment: false,
            replace_instance_id: None,
        })
    }

    /// The configuration every Client of this user's on `channel` reaches its Server with, the
    /// TUI's and the desktop app's alike, so each finds the Server the other started: the state,
    /// data and Config Document directories as `SHAMAN_STATE_DIR`, `SHAMAN_DATA_DIR` and
    /// `SHAMAN_CONFIG_DIR` name them, else this user's own, and the store `SHAMAN_IDENTITY_STORE`
    /// names for a new identity key. The Server it launches is this process's executable until
    /// [`Self::with_server_executable`] names another. A `channel` that could not be chosen fails
    /// it only once those variables are read, so a variable naming no store is told first.
    pub fn for_this_user(channel: impl ChannelName) -> Result<Self> {
        let state_base_dir = match std::env::var_os("SHAMAN_STATE_DIR") {
            Some(path) => PathBuf::from(path),
            None => dirs::state_dir()
                .or_else(dirs::data_local_dir)
                .context("determine the current user's state directory")?
                .join("shaman"),
        };
        let data_base_dir = match std::env::var_os("SHAMAN_DATA_DIR") {
            Some(path) => PathBuf::from(path),
            None => dirs::data_local_dir()
                .context("determine the current user's data directory")?
                .join("shaman"),
        };
        let config_dir = channel::resolve_config_root(
            std::env::var_os("SHAMAN_CONFIG_DIR").as_deref(),
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            dirs::home_dir().as_deref(),
        );
        let identity_store = match std::env::var("SHAMAN_IDENTITY_STORE") {
            Ok(store) => Some(
                store
                    .parse::<channel::IdentityStoreChoice>()
                    .context("read SHAMAN_IDENTITY_STORE")?,
            ),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error).context("read SHAMAN_IDENTITY_STORE"),
        };
        let mut config = Self::new(state_base_dir, channel)?.with_data_dir(data_base_dir);
        if let Some(config_dir) = config_dir {
            config = config.with_config_dir(config_dir);
        }
        if let Some(identity_store) = identity_store {
            config = config.with_identity_store(identity_store);
        }
        Ok(config)
    }

    pub fn with_server_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.server_executable = executable.into();
        self
    }

    /// Replaces a ready Server whose `instance_id` matches `instance_id` on
    /// connect, even when it already runs the same build and wire version.
    ///
    /// On macOS, a reopened desktop app uses this after an update so the
    /// long-lived Server is launched directly by the app bundle (inheriting its
    /// macOS Local Network privacy attribution) instead of remaining attributed
    /// to the detached apply helper.
    pub fn with_replace_instance_id(mut self, instance_id: uuid::Uuid) -> Self {
        self.replace_instance_id = Some(instance_id);
        self
    }

    /// Sets `key` to `value` in the environment of every server this client
    /// launches, over the environment it would otherwise inherit from this
    /// process. A launched server outlives its client and runs whatever
    /// Providers it finds there, so this is how a test keeps a server it
    /// causes to launch away from the Providers installed on its machine —
    /// something no other part of the configuration reaches.
    pub fn with_server_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.server_environment.push((key.into(), value.into()));
        self
    }

    /// Launches every server with only the environment [`Self::with_server_env`]
    /// gives it, none of this process's own: as an update's helper launches the
    /// Server it hands over to, in exactly the environment of the one it
    /// replaced (ADR-0100), whoever started the helper.
    pub fn with_cleared_server_environment(mut self) -> Self {
        self.clears_server_environment = true;
        self
    }

    /// Asks `source` for an environment overlay before each Server this client
    /// launches or replaces, laying the answer over this process's own
    /// environment (and beneath any fixed entries from [`Self::with_server_env`]).
    /// Never called when attaching to a Server already running, and never
    /// cached across starts. The startup timeout counts from after `source`
    /// answers.
    pub fn with_server_environment_source(
        mut self,
        source: Arc<dyn ServerEnvironmentSource>,
    ) -> Self {
        self.server_environment_source = Some(EnvSource(source));
        self
    }

    /// Bounds how long connecting waits for a server to become ready; injectable
    /// so tests can exercise the deadline without waiting out the default.
    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// Bounds how long waiting for a Server goes on, past the startup timeout,
    /// while an update's apply helper is seen at work; injectable so tests can
    /// exercise the bound without waiting out the helper's own budgets.
    pub fn with_apply_wait(mut self, wait: Duration) -> Self {
        self.apply_wait = wait;
        self
    }

    /// Bounds how long a manual stop waits for the target process and runtime
    /// registration to settle.
    pub fn with_stop_timeout(mut self, timeout: Duration) -> Self {
        self.stop_timeout = timeout;
        self
    }

    /// Bounds individual authenticated health probes used by status and
    /// shutdown settlement.
    pub fn with_health_check_timeout(mut self, timeout: Duration) -> Self {
        self.health_check_timeout = timeout;
        self
    }

    /// Overrides startup polling: double the initial interval up to the cap.
    /// Internal timing injection, independent of connection-loss recovery.
    /// Clamp to at least one millisecond so zero cannot create a busy loop.
    pub fn with_readiness_polling(mut self, initial: Duration, max: Duration) -> Self {
        self.initial_readiness_interval = initial.max(Duration::from_millis(1));
        self.max_readiness_interval = max.max(self.initial_readiness_interval);
        self
    }

    /// Overrides the crash-recovery retry schedule (initial wait, doubling up to
    /// the cap); injectable so tests can observe the schedule at millisecond scale.
    pub fn with_recovery_backoff(mut self, initial: Duration, max: Duration) -> Self {
        self.initial_recovery_backoff = initial;
        self.max_recovery_backoff = max;
        self
    }

    /// Bounds each request that moves or checks an Attachment's bytes — its
    /// upload, its fetch, and the check that it is still stored — from
    /// sending it to reading the last of its body, so a Server that takes the
    /// request and then stalls fails it rather than leaving it pending for
    /// good; injectable so tests can meet the deadline in milliseconds.
    pub fn with_attachment_fetch_timeout(mut self, timeout: Duration) -> Self {
        self.attachment_fetch_timeout = timeout;
        self
    }

    /// Bounds how long a single open Session stream may remain completely
    /// silent (including server keepalives) before refreshing from a fresh
    /// snapshot; injectable so tests can trigger single-stream stall refresh
    /// in milliseconds.
    pub fn with_session_silence_timeout(mut self, timeout: Duration) -> Self {
        self.session_silence_timeout = timeout;
        self
    }

    /// Bounds how long a server this client launches waits for the
    /// channel's election lock to come free before conceding the channel to
    /// whoever holds it; injectable so a test can hold a launched server in
    /// its election for as long as it needs to, which the default second
    /// does not allow.
    pub fn with_election_handoff(mut self, handoff: Duration) -> Self {
        self.election_handoff = Some(handoff);
        self
    }

    pub fn with_data_dir(mut self, data_base_dir: impl AsRef<Path>) -> Self {
        self.runtime = self.runtime.with_data_dir(data_base_dir);
        self
    }

    /// Points a server this client launches at the Config Document root,
    /// mirroring how `SHAMAN_CONFIG_DIR` points a real run at one.
    pub fn with_config_dir(mut self, config_dir: impl AsRef<Path>) -> Self {
        self.runtime = self.runtime.with_config_dir(config_dir);
        self
    }

    /// Has a server this client launches keep a new identity key in
    /// `store` whatever its build, as `SHAMAN_IDENTITY_STORE` asks of a real
    /// run.
    pub fn with_identity_store(mut self, store: crate::channel::IdentityStoreChoice) -> Self {
        self.runtime = self.runtime.with_identity_store(store);
        self
    }

    /// Has a server this client launches request `strategy` when creating its
    /// identity key at first use, as `--identity hardware|hybrid|software` asks.
    pub fn with_identity_strategy(
        mut self,
        strategy: crate::protocol::IdentityStrategyChoice,
    ) -> Self {
        self.runtime = self.runtime.with_identity_strategy(strategy);
        self
    }

    pub fn runtime(&self) -> &RuntimeConfig {
        &self.runtime
    }

    pub fn state_dir(&self) -> &Path {
        self.runtime.state_dir()
    }

    pub fn data_dir(&self) -> &Path {
        self.runtime.data_dir()
    }

    pub fn channel(&self) -> &str {
        self.runtime.channel()
    }

    /// The log a Server this client launches writes its output to, in the Channel's state
    /// directory.
    pub fn server_log_path(&self) -> PathBuf {
        launcher::log_path(self)
    }

    /// The last of [`Self::server_log_path`], trimmed; none where the log cannot be read or holds
    /// nothing.
    pub fn server_log_tail(&self) -> Option<String> {
        launcher::read_log_tail(&self.server_log_path())
            .ok()
            .filter(|tail| !tail.is_empty())
    }

    fn descriptor_path(&self) -> PathBuf {
        self.runtime.descriptor_path()
    }

    fn create_private_runtime_dir(&self) -> Result<PathBuf> {
        self.runtime.create_private_runtime_dir()
    }

    fn lock_path(&self) -> PathBuf {
        self.runtime.lock_path()
    }
}

/// A reconnecting Session catalog stream for the Server an Origin names, its
/// events heard among the rest a Client hears. Its lifetime is the interest:
/// dropping it stops the reading and releases its connection.
pub struct SessionCatalogSubscription(shaman_client::SessionCatalogSubscription);

impl SessionCatalogSubscription {
    pub async fn next(&mut self) -> Option<ManagedEvent> {
        self.0.next().await.map(ManagedEvent::from)
    }
}

pub struct ManagedClient {
    events: mpsc::Receiver<ManagedEvent>,
    http: reqwest::Client,
    descriptor: watch::Receiver<RuntimeDescriptor>,
    initial_recovery_backoff: Duration,
    max_recovery_backoff: Duration,
    attachment_fetch_timeout: Duration,
    session_silence_timeout: Duration,
    config_dir: Option<PathBuf>,
    upkeep: Upkeep,
}

/// What keeps a client's Server named to it for as long as the client stands.
enum Upkeep {
    /// A task following the Server, naming each new one, for a client that
    /// stays attached.
    Following(JoinHandle<()>),
    /// The Server as found, which names no other, for one that does not. Held,
    /// since a stream gives up reconnecting once nothing can name a new Server.
    Found {
        _descriptor: watch::Sender<RuntimeDescriptor>,
    },
}

/// Commands addressed to the one Server an Origin names. Remote
/// requests are encoded beneath the local Server's explicit proxy route; the
/// caller never needs to construct or understand that route.
#[derive(Clone)]
pub struct OriginClient {
    commands: SessionCommands,
}

/// What [`ManagedClient::attach_if_running`] found.
pub enum Attachment {
    /// The Server running, ready, and the health it was found with.
    Attached(Box<ManagedClient>, Box<Health>),
    /// No Server runs, nor is any on its way up or down.
    NoneRunning,
    /// A Server is there and did not become ready in time, as this says why.
    NotReady(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServerStatus {
    Missing,
    Starting(Health),
    Ready(Health),
    Stopping(Health),
    Failed(Health),
    Stale(String),
    Unreachable(String),
}

impl std::fmt::Display for ServerStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(formatter, "Shaman server missing (no runtime registration)"),
            Self::Starting(health) => write!(
                formatter,
                "Shaman server starting (pid {}, instance {})",
                health.pid, health.instance_id
            ),
            Self::Ready(health) => write!(
                formatter,
                "Shaman server ready (pid {}, instance {})",
                health.pid, health.instance_id
            ),
            Self::Stopping(health) => write!(
                formatter,
                "Shaman server stopping (pid {}, instance {})",
                health.pid, health.instance_id
            ),
            Self::Failed(health) => write!(
                formatter,
                "Shaman server failed (pid {}, instance {})",
                health.pid, health.instance_id
            ),
            Self::Stale(reason) => {
                write!(formatter, "Shaman server registration stale: {reason}")
            }
            Self::Unreachable(reason) => write!(formatter, "Shaman server unreachable: {reason}"),
        }
    }
}

impl ManagedClient {
    pub async fn connect(config: ManagedClientConfig) -> Result<Self> {
        recovery::connect(config, &|_| {}).await
    }

    /// [`Self::connect`], reporting each [`ConnectStage`] to `stages` as the connect reaches it,
    /// for a client that shows its reader how the start is going. A connect that finds no Server to
    /// attach to for a reason a [`StartupFailure`] names fails with a [`StartupError`].
    pub async fn connect_reporting(
        config: ManagedClientConfig,
        stages: impl Fn(ConnectStage) + Send + Sync,
    ) -> Result<Self> {
        recovery::connect(config, &stages).await
    }

    /// A client for one command: it reaches the Channel's Server just as
    /// [`Self::connect`] does, launching or replacing one where it must, and
    /// opens no stream and recovers nothing, so a Server going away ends what
    /// the command was doing and the next command starts another. Answers the
    /// Server's health too, where this is what brought it about.
    pub async fn for_one_command(config: ManagedClientConfig) -> Result<(Self, Option<Health>)> {
        recovery::for_one_command(config).await
    }

    /// A client of the Channel's Server where one is running, hearing its event stream: unlike
    /// [`Self::for_one_command`] it launches, replaces and recovers nothing, so a Server stopped by hand stays
    /// stopped, as `shaman update` needs (ADR-0099). A Server there but not ready — starting, stopping, holding the
    /// election unregistered, or not answering — is waited on for the startup timeout to become ready, and is
    /// [`Attachment::NotReady`] after; [`Attachment::NoneRunning`] is the Channel held by no Server at all.
    pub async fn attach_if_running(config: ManagedClientConfig) -> Result<Attachment> {
        recovery::attach_if_running(config).await
    }

    pub async fn next(&mut self) -> Option<ManagedEvent> {
        self.events.recv().await
    }

    /// A client of no Server at all, for a test of what a client does with
    /// events it is handed rather than with requests it sends: it reports no
    /// events, and every request it sends fails.
    #[cfg(any(test, feature = "test-support"))]
    pub fn offline() -> Self {
        Self::reaching("http://127.0.0.1:9")
    }

    /// A client of whatever answers at `base_url`, for a test standing in a
    /// Server of its own: it reports no events and its requests go there,
    /// retrying at millisecond scale for as long as the client is held.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reaching(base_url: &str) -> Self {
        Self::reaching_fed(base_url, mpsc::channel(1).1)
    }

    /// A client of no Server whose lifecycle is fed by the sender it is
    /// returned with, holding up to `capacity` events not yet taken, and goes
    /// on for as long as the sender is held: for a test of what a client
    /// does while its Server stands, with every request it sends failing.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fed_by(capacity: usize) -> (mpsc::Sender<ManagedEvent>, Self) {
        Self::fed_reaching("http://127.0.0.1:9", capacity)
    }

    /// The server run to attach to in a fixture-fed client.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fed_instance_id(&self) -> uuid::Uuid {
        self.descriptor.borrow().identity.instance_id
    }

    /// [`Self::fed_by`], its requests going to whatever answers at
    /// `base_url`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fed_reaching(base_url: &str, capacity: usize) -> (mpsc::Sender<ManagedEvent>, Self) {
        let (feed, events) = mpsc::channel(capacity);
        (feed, Self::reaching_fed(base_url, events))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn reaching_fed(base_url: &str, events: mpsc::Receiver<ManagedEvent>) -> Self {
        let (descriptor_tx, descriptor) = watch::channel(RuntimeDescriptor::new(
            base_url.to_owned(),
            "offline-token".to_owned(),
            crate::protocol::ServerIdentity {
                instance_id: uuid::Uuid::new_v4(),
                pid: std::process::id(),
                protocol_version: crate::protocol::PROTOCOL_VERSION,
                build_identity: "offline".to_owned(),
            },
        ));
        Self {
            events,
            http: crate::loopback_http_client(),
            descriptor,
            initial_recovery_backoff: Duration::from_millis(1),
            max_recovery_backoff: Duration::from_millis(1),
            attachment_fetch_timeout: ATTACHMENT_FETCH_TIMEOUT,
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            config_dir: None,
            upkeep: Upkeep::Found {
                _descriptor: descriptor_tx,
            },
        }
    }

    pub fn config_dir(&self) -> Option<&Path> {
        self.config_dir.as_deref()
    }

    pub fn for_origin(&self, origin: Origin) -> OriginClient {
        OriginClient {
            commands: self.session_commands_for(origin),
        }
    }

    pub async fn preview_checkout_removal(
        &self,
        target: crate::protocol::CheckoutRemovalTarget,
    ) -> Result<crate::protocol::CheckoutRemovalPreview> {
        self.session_commands()
            .preview_checkout_removal(target)
            .await
    }
    pub async fn remove_checkout(
        &self,
        request: crate::protocol::RemoveCheckoutRequest,
    ) -> Result<crate::protocol::RemoveCheckoutResult> {
        self.session_commands().remove_checkout(request).await
    }
    pub async fn prepare_checkout(
        &self,
        request: crate::protocol::PrepareCheckoutRequest,
    ) -> Result<crate::protocol::PrepareCheckoutResult> {
        self.session_commands().prepare_checkout(request).await
    }

    pub async fn create_session(&self, request: CreateSessionRequest) -> Result<SessionSnapshot> {
        self.session_commands().create_session(request).await
    }

    /// The Workspace most recently worked in on this Client's own Server, or
    /// `request`'s fallback where none can be opened: where a Client with no
    /// directory of its own to begin in opens.
    pub async fn recent_workspace(
        &self,
        request: crate::protocol::RecentWorkspaceRequest,
    ) -> Result<crate::protocol::ResolvedWorkspace> {
        self.administration().recent_workspace(request).await
    }

    /// The Sidekick Workspace of this Client's own Server, made there first if
    /// it is not there yet: a Session begun in it is a Sidekick's.
    pub async fn sidekick_workspace(&self) -> Result<crate::protocol::ResolvedWorkspace> {
        self.session_commands().sidekick_workspace().await
    }

    pub async fn admit_prompt(
        &self,
        session_id: SessionId,
        request: AdmitPromptRequest,
    ) -> Result<Prompt> {
        self.session_commands()
            .admit_prompt(session_id, request)
            .await
    }

    pub async fn upload_attachment(&self, png: Vec<u8>) -> Result<AttachmentDescriptor> {
        self.session_commands().upload_attachment(png).await
    }

    pub async fn fetch_attachment(
        &self,
        attachment_id: &AttachmentId,
    ) -> Result<(String, Vec<u8>)> {
        self.session_commands()
            .fetch_attachment(attachment_id)
            .await
    }

    pub async fn attachment_exists(&self, attachment_id: &AttachmentId) -> Result<bool> {
        self.session_commands()
            .attachment_exists(attachment_id)
            .await
    }

    pub async fn update_agent_selection(
        &self,
        session_id: SessionId,
        request: UpdateAgentSelectionRequest,
    ) -> Result<AgentSelection> {
        self.session_commands()
            .update_agent_selection(session_id, request)
            .await
    }

    pub async fn update_approval_posture(
        &self,
        session_id: SessionId,
        request: UpdateApprovalPostureRequest,
    ) -> Result<SessionApprovalPosture> {
        self.session_commands()
            .update_approval_posture(session_id, request)
            .await
    }

    pub async fn confirm_landing_agent_selection(
        &self,
        selection: AgentSelection,
    ) -> Result<AgentSelection> {
        self.session_commands()
            .confirm_landing_agent_selection(selection)
            .await
    }

    /// Changes one Setting in the server's Config Document. The answer is the
    /// effective-settings snapshot the edit leaves in force, which every
    /// attached client — this one included — also receives on its event stream.
    pub async fn mutate_setting(&self, mutation: SettingMutation) -> Result<SettingsSnapshot> {
        self.administration().mutate_setting(mutation).await
    }

    /// Hands over a choice made on the Landing for this machine to remember.
    pub async fn remember_landing_choice(
        &self,
        choice: &crate::protocol::LandingChoice,
    ) -> Result<()> {
        self.administration().remember_landing_choice(choice).await
    }

    /// Marks the Client's own Server onboarded, wherever the Landing stands.
    /// Every attached Client — this one included — hears
    /// [`ManagedEvent::Onboarded`] the first time it is.
    pub async fn mark_onboarded(&self) -> Result<()> {
        self.administration().mark_onboarded().await
    }

    pub async fn issue_invite(&self, request: IssueInviteRequest) -> Result<IssuedInvite> {
        self.administration().issue_invite(request).await
    }

    /// Makes the Client's own Server ready to issue an Invite: Serving turned on
    /// where it was off, or asked for again where it could not start.
    pub async fn prepare_serving(&self) -> Result<crate::protocol::ServingPreparation> {
        self.administration().prepare_serving().await
    }

    /// Enables host-only WSL serving on the Client's own Server without
    /// enabling LAN or Relays.
    pub async fn enable_wsl_serving(
        &self,
        request: crate::protocol::EnableWslServingRequest,
    ) -> Result<crate::protocol::EnableWslServingResponse> {
        self.administration().enable_wsl_serving(request).await
    }

    /// Whether the Client's own Server is Serving, changing nothing.
    pub async fn serving_standing(&self) -> Result<crate::protocol::ServingStanding> {
        self.administration().serving_standing().await
    }

    /// An Invite from the Client's own Server offering the kinds of way asked
    /// for, for the Server to say which those are, turning Serving on first.
    pub async fn offer_invite(
        &self,
        request: crate::protocol::OfferInviteRequest,
    ) -> Result<crate::protocol::InviteOfferAnswer> {
        self.administration().offer_invite(request).await
    }

    /// Reads whether `interactive_pairing` is currently enabled on this Server.
    pub async fn interactive_pairing_status(
        &self,
    ) -> Result<crate::protocol::interactive_pairing::InteractivePairingStatus> {
        self.administration().interactive_pairing_status().await
    }

    /// Explicitly opens ONE interactive pairing attempt on `D` owned by
    /// `request.owner_id`.
    pub async fn open_interactive_desktop(
        &self,
        request: crate::protocol::interactive_pairing::OpenInteractiveDesktopRequest,
    ) -> Result<InteractiveDesktopStream> {
        self.administration()
            .open_interactive_desktop(request)
            .await
    }

    /// Submits the user-typed `L -> D` code on `D` as `request.owner_id`.
    pub async fn submit_interactive_desktop_code(
        &self,
        request: crate::protocol::interactive_pairing::SubmitInteractiveCodeRequest,
    ) -> Result<crate::protocol::interactive_pairing::InteractiveDesktopSubmitAnswer> {
        self.administration()
            .submit_interactive_desktop_code(request)
            .await
    }

    /// Cancels `D`'s active interactive pairing attempt as `request.owner_id`.
    pub async fn cancel_interactive_desktop(
        &self,
        request: crate::protocol::interactive_pairing::CancelInteractiveRequest,
    ) -> Result<crate::protocol::interactive_pairing::InteractiveDesktopCancelAnswer> {
        self.administration()
            .cancel_interactive_desktop(request)
            .await
    }

    /// Starts ONE locked interactive pairing exchange on `L` owned by
    /// `request.owner_id`.
    pub async fn start_interactive_laptop(
        &self,
        request: crate::protocol::interactive_pairing::StartInteractiveLaptopRequest,
    ) -> Result<InteractiveLaptopStream> {
        self.administration()
            .start_interactive_laptop(request)
            .await
    }

    /// Submits the user-typed `D -> L` code on `L` as `request.owner_id`.
    pub async fn submit_interactive_laptop_code(
        &self,
        request: crate::protocol::interactive_pairing::SubmitInteractiveCodeRequest,
    ) -> Result<crate::protocol::interactive_pairing::InteractiveLaptopSubmitAnswer> {
        self.administration()
            .submit_interactive_laptop_code(request)
            .await
    }

    /// Cancels `L`'s active interactive pairing exchange as `request.owner_id`.
    pub async fn cancel_interactive_laptop(
        &self,
        request: crate::protocol::interactive_pairing::CancelInteractiveRequest,
    ) -> Result<crate::protocol::interactive_pairing::InteractiveLaptopCancelAnswer> {
        self.administration()
            .cancel_interactive_laptop(request)
            .await
    }

    pub async fn preview_invite(
        &self,
        invite: impl Into<crate::protocol::InviteText>,
    ) -> Result<InvitePreview> {
        self.administration().preview_invite(invite.into()).await
    }

    pub async fn prepare_invite(&self, request: PrepareInviteRequest) -> Result<PreparedInvite> {
        self.administration().prepare_invite(request).await
    }

    pub async fn redeem_invite(&self, request: RedeemInviteRequest) -> Result<Remote> {
        self.administration().redeem_invite(request).await
    }

    pub async fn list_peers(&self) -> Result<Vec<Peer>> {
        self.administration().list_peers().await
    }

    pub async fn list_remotes(&self) -> Result<Vec<Remote>> {
        self.administration().list_remotes().await
    }

    pub async fn probe_remote(&self, name: &str) -> Result<RemoteHealth> {
        self.administration().probe_remote(name).await
    }

    pub async fn probe_remote_with_wake(&self, name: &str, wake: bool) -> Result<RemoteHealth> {
        self.administration()
            .probe_remote_with_wake(name, wake)
            .await
    }

    pub async fn update_peer(
        &self,
        peer_id: &str,
        request: &crate::protocol::UpdatePeerRequest,
    ) -> Result<Peer> {
        self.administration().update_peer(peer_id, request).await
    }

    pub async fn set_peer_network_sharing(&self, peer_id: &str, share: bool) -> Result<Peer> {
        self.administration()
            .set_peer_network_sharing(peer_id, share)
            .await
    }

    pub async fn set_remote_network_sharing(
        &self,
        name: &str,
        share: bool,
    ) -> Result<crate::protocol::Remote> {
        self.administration()
            .set_remote_network_sharing(name, share)
            .await
    }

    pub async fn remove_peer(&self, peer_id: &str) -> Result<()> {
        self.administration().remove_peer(peer_id).await
    }

    /// Removes every Peer of the Client's own Server at once and discards
    /// whatever Invite stands.
    pub async fn remove_every_peer(&self) -> Result<crate::protocol::PeersRemoved> {
        self.administration().remove_every_peer().await
    }

    pub async fn remove_remote(&self, name: &str) -> Result<RemoteRemoval> {
        self.administration().remove_remote(name).await
    }

    pub async fn set_remote_icon(&self, name: &str, icon: &str) -> Result<()> {
        self.administration().set_remote_icon(name, icon).await
    }

    pub async fn rename_remote(&self, name: &str, new_name: &str) -> Result<()> {
        self.administration().rename_remote(name, new_name).await
    }

    /// The Relays the Client's own Server holds entries for, wherever the
    /// Landing stands, as they stand at the listing's revision.
    pub async fn list_relays(&self) -> Result<RelayListing> {
        self.administration().list_relays().await
    }

    /// The offers to pair back the Client's own Server holds and has made.
    pub async fn list_offers(&self) -> Result<crate::protocol::PairBackOffers> {
        self.administration().list_offers().await
    }

    /// Answers an offer the Client's own Server holds, as its user.
    pub async fn answer_offer(
        &self,
        id: uuid::Uuid,
        answer: crate::protocol::AnswerOfferRequest,
    ) -> Result<()> {
        self.administration().answer_offer(id, answer).await
    }

    /// Withdraws an offer the Client's own Server made, as its user.
    pub async fn withdraw_offer(&self, id: uuid::Uuid) -> Result<()> {
        self.administration().withdraw_offer(id).await
    }

    /// Claims of the Client's own Server, as the Client run `claimant`, the
    /// Notice of the offer `id`: whether it gave this Client that Notice, to
    /// raise, as it gives it the first Client to claim it and no other.
    pub async fn claim_offer_notice(&self, id: uuid::Uuid, claimant: uuid::Uuid) -> Result<bool> {
        self.administration().claim_offer_notice(id, claimant).await
    }

    /// Claims of the Client's own Server, as the Client run `claimant`, the
    /// Notice of the Relay at `address` coming to need a login in `lapse`:
    /// whether it gave this Client that Notice, to raise, as it gives it the
    /// first Client to claim it and no other.
    pub async fn claim_relay_login_needed_notice(
        &self,
        address: &str,
        lapse: uuid::Uuid,
        claimant: uuid::Uuid,
    ) -> Result<bool> {
        self.administration()
            .claim_relay_login_needed_notice(address, lapse, claimant)
            .await
    }

    pub async fn add_relay(&self, address: impl Into<String>) -> Result<Relay> {
        self.administration().add_relay(address.into()).await
    }

    /// Has the Client's own Server ask the Relay at `address` which other
    /// machines are logged in there, answering how it answered within the
    /// Server's bound on that.
    pub async fn list_relay_machines(&self, address: &str) -> Result<RelayMachines> {
        self.administration().list_relay_machines(address).await
    }

    /// A login at the Relay at `address`, as a reader asks for one where a Login
    /// may stand: the one under way there, or one the Client's own Server begins.
    pub async fn begin_relay_login(&self, address: &str) -> Result<RelayLogin> {
        match self.log_in_at_relay(address, true).await?.standing {
            crate::protocol::RelayLoginStanding::UnderWay { login }
            | crate::protocol::RelayLoginStanding::Begun { login } => Ok(login),
            crate::protocol::RelayLoginStanding::Standing { .. } => {
                bail!("the Server began no login at the Relay")
            }
        }
    }

    /// Has the Client's own Server log in at the Relay at `address`, which it
    /// decides: a login under way is left to go on, and one is begun only where
    /// no Login stands, or `afresh` asks for one regardless.
    pub async fn log_in_at_relay(
        &self,
        address: &str,
        afresh: bool,
    ) -> Result<crate::protocol::RelayLoginLead> {
        self.administration().log_in_at_relay(address, afresh).await
    }

    /// Waits for the latest login begun at the Relay at `address` to end,
    /// answering how it did.
    pub async fn follow_relay_login(&self, address: &str) -> Result<RelayLogin> {
        self.administration().follow_relay_login(address).await
    }

    pub async fn remove_relay(&self, address: &str) -> Result<RelayRemoval> {
        self.administration().remove_relay(address).await
    }

    /// Chooses whether the Client's own Server Serves through the Relay at
    /// `address`, answering the Relay as it then stands.
    pub async fn set_relay_serve_through(
        &self,
        address: &str,
        serve_through: bool,
    ) -> Result<Relay> {
        self.administration()
            .set_relay_serve_through(address, serve_through)
            .await
    }

    /// Every Provider the Client's own Server hosts, wherever the Landing
    /// stands: those found on its machine and never turned on included, as it
    /// finds them now. This and each method setting the Providers up beside it
    /// refuse with a [`ProviderRefusal`], whose kind tells a malformed request
    /// from one naming nothing, one in conflict, and one the ACP Registry
    /// failed.
    pub async fn provider_inventory(&self) -> Result<crate::protocol::ProviderInventory> {
        self.administration().provider_inventory().await
    }

    /// The ACP Registry as the Client's own Server may install from it, read
    /// afresh where `refresh` asks or what it read last is too old.
    pub async fn acp_registry_catalog(
        &self,
        refresh: bool,
    ) -> Result<crate::protocol::RegistryCatalog> {
        self.administration().acp_registry_catalog(refresh).await
    }

    /// Has the Client's own Server install `provider` from the ACP Registry,
    /// answering once it is installed, however long its download takes.
    pub async fn install_registry_provider(
        &self,
        provider: &crate::protocol::ProviderId,
        request: &crate::protocol::RegistryInstallRequest,
    ) -> Result<crate::protocol::RegistryInstall> {
        self.administration()
            .install_registry_provider(provider, request)
            .await
    }

    /// Has the Client's own Server update `provider` to what the ACP
    /// Registry offers now.
    pub async fn update_registry_provider(
        &self,
        provider: &crate::protocol::ProviderId,
        request: &crate::protocol::RegistryInstallRequest,
    ) -> Result<crate::protocol::RegistryUpdate> {
        self.administration()
            .update_registry_provider(provider, request)
            .await
    }

    /// Has the Client's own Server uninstall `provider`, installed from the
    /// ACP Registry, unless a Session on it is Working.
    pub async fn uninstall_registry_provider(
        &self,
        provider: &crate::protocol::ProviderId,
    ) -> Result<()> {
        self.administration()
            .uninstall_registry_provider(provider)
            .await
    }

    /// Defines `provider` by hand on the Client's own Server, or edits the
    /// user's definition of it, answering it as that Server now hosts it.
    pub async fn define_manual_provider(
        &self,
        provider: &crate::protocol::ProviderId,
        definition: &crate::protocol::ManualAcpProvider,
    ) -> Result<crate::protocol::ManualAcpProviderSaved> {
        self.administration()
            .define_manual_provider(provider, definition)
            .await
    }

    pub async fn remove_manual_provider(
        &self,
        provider: &crate::protocol::ProviderId,
    ) -> Result<()> {
        self.administration().remove_manual_provider(provider).await
    }

    pub async fn subscribe_session(&self, session_id: SessionId) -> Result<SessionSubscription> {
        self.session_commands().subscribe_session(session_id).await
    }

    pub async fn promote_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt> {
        self.session_commands()
            .promote_prompt(session_id, prompt_id)
            .await
    }

    pub async fn cancel_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt> {
        self.session_commands()
            .cancel_prompt(session_id, prompt_id)
            .await
    }

    /// Stops what the Session is doing: its active Turn along with the
    /// Subagents it spawned, or — with no Turn active — its working Subagents
    /// alone. Interrupting a Subagent's own Session stops that one Subagent.
    pub async fn submit_questionnaire(
        &self,
        session_id: SessionId,
        id: crate::protocol::QuestionnaireId,
        submission: crate::protocol::QuestionnaireSubmission,
    ) -> Result<()> {
        self.session_commands()
            .submit_questionnaire(session_id, id, submission)
            .await
    }

    pub async fn submit_decision(
        &self,
        session_id: SessionId,
        id: crate::protocol::ApprovalId,
        decision: crate::protocol::Decision,
    ) -> Result<()> {
        self.session_commands()
            .submit_decision(session_id, id, decision)
            .await
    }

    pub async fn interrupt_session(&self, session_id: SessionId) -> Result<()> {
        self.session_commands().interrupt_session(session_id).await
    }

    /// Asks the Session's Provider to compact its context now, which begins
    /// a Turn of its own holding that Compaction (ADR 0041). A refusal carries
    /// its typed [`crate::protocol::SessionError`].
    pub async fn compact_session(
        &self,
        session_id: SessionId,
        request: crate::protocol::CompactSessionRequest,
    ) -> Result<()> {
        self.session_commands()
            .compact_session(session_id, request)
            .await
    }

    /// Asks the Session's Provider what occupies its context now. A refusal
    /// carries its typed [`crate::protocol::SessionError`].
    pub async fn context_breakdown(
        &self,
        session_id: SessionId,
    ) -> Result<crate::protocol::ContextBreakdown> {
        self.session_commands().context_breakdown(session_id).await
    }

    /// The diffs the Session's File Change `activity_id` keeps: none from
    /// a Server from before it kept any (ADR-0085).
    pub async fn file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: crate::protocol::ActivityId,
    ) -> Result<crate::protocol::FileChangeDiffs> {
        self.session_commands()
            .file_change_diffs(session_id, activity_id)
            .await
    }

    pub async fn fetch_visual_summary(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<crate::protocol::PublishedVisualSummary> {
        self.session_commands()
            .fetch_visual_summary(session_id, visual_id)
            .await
    }

    pub async fn fetch_visual_still(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        self.session_commands()
            .fetch_visual_still(session_id, visual_id)
            .await
    }

    pub async fn fetch_visual_document(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        self.session_commands()
            .fetch_visual_document(session_id, visual_id)
            .await
    }

    pub async fn fetch_visual_asset(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
        content_hash: &str,
    ) -> Result<(String, Vec<u8>)> {
        self.session_commands()
            .fetch_visual_asset(session_id, visual_id, content_hash)
            .await
    }

    pub async fn fetch_visual_export(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        self.session_commands()
            .fetch_visual_export(session_id, visual_id)
            .await
    }

    /// Interrupts the Session and reports what the interrupt did: stopped work,
    /// or the undelivered Prompt it withdrew (ADR 0024).
    pub async fn interrupt_session_reporting_outcome(
        &self,
        session_id: SessionId,
    ) -> Result<InterruptOutcome> {
        self.session_commands()
            .interrupt_session_reporting_outcome(session_id)
            .await
    }

    pub async fn read_session(&self, session_id: SessionId) -> Result<SessionSnapshot> {
        self.session_commands().read_session(session_id).await
    }

    pub async fn delete_session(&self, session_id: SessionId) -> Result<()> {
        self.session_commands().delete_session(session_id).await
    }

    pub async fn settle_session(
        &self,
        session_id: SessionId,
        settled: bool,
    ) -> Result<SessionSummary> {
        self.session_commands()
            .settle_session(session_id, settled)
            .await
    }

    /// Sets a Session's Icon to a user's choice from the Icon Catalog by
    /// name, refused where the Catalog does not carry it.
    pub async fn set_session_icon(
        &self,
        session_id: SessionId,
        icon: &str,
    ) -> Result<SessionSummary> {
        self.session_commands()
            .set_session_icon(session_id, icon)
            .await
    }

    /// Renames a Session to a Title the user wrote, refused where it is blank
    /// or runs past what a Title may carry.
    pub async fn set_session_title(
        &self,
        session_id: SessionId,
        title: &str,
    ) -> Result<SessionSummary> {
        self.session_commands()
            .set_session_title(session_id, title)
            .await
    }

    /// Moves a Session to another directory of its Server, refused — the
    /// Session left where it was — where the destination names no directory
    /// an Agent can work in, or the Session cannot Move now.
    pub async fn move_session(
        &self,
        session_id: SessionId,
        request: &MoveSessionRequest,
    ) -> Result<MoveOutcome> {
        self.session_commands()
            .move_session(session_id, request)
            .await
    }

    /// Whether the Session's Origin would derive a Title proposal for it.
    pub async fn session_title_proposal_offered(&self, session_id: SessionId) -> Result<bool> {
        self.session_commands()
            .session_title_proposal_offered(session_id)
            .await
    }

    /// Derives a Title proposal from a Session's Prompts so far, changing
    /// nothing about the Session.
    pub async fn propose_session_title(&self, session_id: SessionId) -> Result<String> {
        self.session_commands()
            .propose_session_title(session_id)
            .await
    }

    /// Sets a Workspace's Icon to a user's own choice from the Icon Catalog by
    /// name, refused where the Catalog does not carry it or where this Client's
    /// own local server does not know the Workspace. A Remote Workspace's own
    /// choice reaches it through [`Self::for_origin`] instead, the way every other
    /// Remote-addressed command does.
    pub async fn set_workspace_icon(&self, workspace_id: &WorkspaceId, icon: &str) -> Result<()> {
        self.session_commands()
            .set_workspace_icon(workspace_id, icon)
            .await
    }

    /// Sets a Workspace's Description to the user's own text, or clears it
    /// where the text is blank, refused where this Client's own local server
    /// cannot tell the Workspace is its own or the text runs longer than a
    /// Description may. `path`, where the Workspace is presented, is what lets
    /// the server take as its own a Workspace no Session has been begun in yet.
    /// A Remote Workspace's own reaches it through [`Self::for_origin`] instead,
    /// the way its chosen Icon does.
    pub async fn set_workspace_description(
        &self,
        workspace_id: &WorkspaceId,
        path: Option<&std::path::Path>,
        description: &str,
    ) -> Result<()> {
        self.session_commands()
            .set_workspace_description(workspace_id, path, description)
            .await
    }

    pub async fn view_session(
        &self,
        session_id: SessionId,
        request: ViewSessionRequest,
    ) -> Result<SessionSummary> {
        self.session_commands()
            .view_session(session_id, request)
            .await
    }

    pub async fn list_sessions(&self, workspace: Option<&Path>) -> Result<Vec<SessionListItem>> {
        self.session_commands().list_sessions(workspace).await
    }

    /// Every Workspace this Client's own Server knows, as its Workspace
    /// Registry lists them, spelled in that Server's own paths.
    pub async fn list_workspaces(&self) -> Result<WorkspaceListing> {
        self.session_commands().list_workspaces().await
    }

    pub async fn list_models(&self) -> Result<ModelCatalog> {
        self.session_commands().list_models().await
    }

    pub async fn refresh_models(&self) -> Result<ModelCatalog> {
        self.session_commands().refresh_models().await
    }

    /// Asks the server to discover the Models of every Provider it has not
    /// yet heard from this process. The answer arrives as Model Catalog
    /// events, not here.
    pub async fn warm_models(&self) -> Result<()> {
        self.session_commands().warm_models().await
    }

    pub async fn list_skills(&self, request: SkillCatalogRequest) -> Result<SkillCatalog> {
        self.session_commands().list_skills(request).await
    }

    pub async fn refresh_skills(&self, request: SkillCatalogRequest) -> Result<SkillCatalog> {
        self.session_commands().refresh_skills(request).await
    }

    pub async fn attach_session(&self, session_id: SessionId) -> Result<SessionSubscription> {
        self.session_commands().attach_session(session_id).await
    }

    /// Subscribes to the tree `session_id` belongs to on the local Server.
    pub fn subscribe_subagent_tree(&self, session_id: SessionId) -> SubagentTreeSubscription {
        self.session_commands().subscribe_subagent_tree(session_id)
    }

    /// The commands a Peer may ask, sent to this Client's own Server.
    pub fn session_commands(&self) -> SessionCommands {
        self.session_commands_for(Origin::Local)
    }

    /// The commands a Peer may ask, sent to the Server `origin` names over a
    /// loopback transport through this Client's own Server: the same commands
    /// and readers a thin Client runs over a Pairing transport.
    pub fn session_commands_for(&self, origin: Origin) -> SessionCommands {
        SessionCommands::new(
            std::sync::Arc::new(loopback::LoopbackTransport::new(
                self.http.clone(),
                self.descriptor.clone(),
                origin,
            )),
            SessionCommandTimings {
                initial_recovery_backoff: self.initial_recovery_backoff,
                max_recovery_backoff: self.max_recovery_backoff,
                attachment_fetch_timeout: self.attachment_fetch_timeout,
                session_silence_timeout: self.session_silence_timeout,
            },
        )
    }

    /// The administration of this Client's own Server.
    pub fn administration(&self) -> Administration {
        Administration::new(self.http.clone(), self.descriptor.clone())
    }

    /// Pin an access effect to the local server that was reviewed. A task
    /// first polled after recovery must never follow a replacement descriptor.
    pub fn attached_administration(&self, run: Option<uuid::Uuid>) -> Administration {
        Administration::for_run(self.http.clone(), self.descriptor.borrow().clone(), run)
    }
}

impl OriginClient {
    pub fn subscribe_catalog(&self) -> SessionCatalogSubscription {
        SessionCatalogSubscription(self.commands.subscribe_catalog())
    }

    /// Subscribes to the tree `session_id` belongs to, headed by its top-level
    /// Session, on the Server this Origin names.
    pub fn subscribe_subagent_tree(&self, session_id: SessionId) -> SubagentTreeSubscription {
        self.commands.subscribe_subagent_tree(session_id)
    }

    pub async fn preview_checkout_removal(
        &self,
        target: crate::protocol::CheckoutRemovalTarget,
    ) -> Result<crate::protocol::CheckoutRemovalPreview> {
        self.commands.preview_checkout_removal(target).await
    }
    pub async fn remove_checkout(
        &self,
        request: crate::protocol::RemoveCheckoutRequest,
    ) -> Result<crate::protocol::RemoveCheckoutResult> {
        self.commands.remove_checkout(request).await
    }
    pub async fn prepare_checkout(
        &self,
        request: crate::protocol::PrepareCheckoutRequest,
    ) -> Result<crate::protocol::PrepareCheckoutResult> {
        self.commands.prepare_checkout(request).await
    }

    pub async fn create_session(&self, request: CreateSessionRequest) -> Result<SessionSnapshot> {
        self.commands.create_session(request).await
    }

    pub async fn resolve_workspace(
        &self,
        request: ResolveWorkspaceRequest,
    ) -> Result<crate::protocol::ResolvedWorkspace> {
        self.commands.resolve_workspace(request).await
    }

    /// One directory of the Server this Origin names, read there for the
    /// Directory Browser: its root, the root's parent, and its child
    /// directories.
    pub async fn list_directory(
        &self,
        request: crate::protocol::ListDirectoryRequest,
    ) -> Result<crate::protocol::DirectoryListing> {
        self.commands.list_directory(request).await
    }

    /// The Usage Metrics of every Session living on the Server this Origin
    /// names, in the buckets `query` cuts. A refused query carries its typed
    /// [`crate::protocol::SessionError`].
    pub async fn usage_metrics(
        &self,
        query: &crate::protocol::UsageMetricsQuery,
    ) -> Result<crate::protocol::UsageMetricsReport> {
        self.commands.usage_metrics(query).await
    }

    /// The Insights of every Session living on the Server this Origin names,
    /// over `query`'s interval. A refused query carries its typed
    /// [`crate::protocol::SessionError`].
    pub async fn insights(
        &self,
        query: &crate::protocol::InsightsQuery,
    ) -> Result<crate::protocol::InsightsReport> {
        self.commands.insights(query).await
    }

    /// The Sidekick Workspace of the Server this Origin names,
    /// made there first if it is not there yet.
    pub async fn sidekick_workspace(&self) -> Result<crate::protocol::ResolvedWorkspace> {
        self.commands.sidekick_workspace().await
    }

    pub async fn admit_prompt(
        &self,
        session_id: SessionId,
        request: AdmitPromptRequest,
    ) -> Result<Prompt> {
        self.commands.admit_prompt(session_id, request).await
    }

    pub async fn upload_attachment(&self, png: Vec<u8>) -> Result<AttachmentDescriptor> {
        self.commands.upload_attachment(png).await
    }

    pub async fn fetch_attachment(
        &self,
        attachment_id: &AttachmentId,
    ) -> Result<(String, Vec<u8>)> {
        self.commands.fetch_attachment(attachment_id).await
    }

    pub async fn attachment_exists(&self, attachment_id: &AttachmentId) -> Result<bool> {
        self.commands.attachment_exists(attachment_id).await
    }

    pub async fn update_agent_selection(
        &self,
        session_id: SessionId,
        request: UpdateAgentSelectionRequest,
    ) -> Result<AgentSelection> {
        self.commands
            .update_agent_selection(session_id, request)
            .await
    }

    pub async fn update_approval_posture(
        &self,
        session_id: SessionId,
        request: UpdateApprovalPostureRequest,
    ) -> Result<SessionApprovalPosture> {
        self.commands
            .update_approval_posture(session_id, request)
            .await
    }

    pub async fn confirm_landing_agent_selection(
        &self,
        selection: AgentSelection,
    ) -> Result<AgentSelection> {
        self.commands
            .confirm_landing_agent_selection(selection)
            .await
    }

    pub async fn subscribe_session(&self, session_id: SessionId) -> Result<SessionSubscription> {
        self.commands.subscribe_session(session_id).await
    }

    pub async fn promote_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt> {
        self.commands.promote_prompt(session_id, prompt_id).await
    }

    pub async fn cancel_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
    ) -> Result<Prompt> {
        self.commands.cancel_prompt(session_id, prompt_id).await
    }

    pub async fn submit_decision(
        &self,
        session_id: SessionId,
        id: crate::protocol::ApprovalId,
        decision: crate::protocol::Decision,
    ) -> Result<()> {
        self.commands
            .submit_decision(session_id, id, decision)
            .await
    }

    pub async fn interrupt_session(&self, session_id: SessionId) -> Result<()> {
        self.commands.interrupt_session(session_id).await
    }

    /// Asks the Session's Provider to compact its context now, which begins
    /// a Turn of its own holding that Compaction (ADR 0041).
    pub async fn compact_session(
        &self,
        session_id: SessionId,
        request: crate::protocol::CompactSessionRequest,
    ) -> Result<()> {
        self.commands.compact_session(session_id, request).await
    }

    /// Asks the Session's Provider what occupies its context now.
    pub async fn context_breakdown(
        &self,
        session_id: SessionId,
    ) -> Result<crate::protocol::ContextBreakdown> {
        self.commands.context_breakdown(session_id).await
    }

    /// The diffs the Session's File Change `activity_id` keeps, on the Server
    /// this Origin names: none from a Server from before it kept any
    /// (ADR-0085).
    pub async fn file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: crate::protocol::ActivityId,
    ) -> Result<crate::protocol::FileChangeDiffs> {
        self.commands
            .file_change_diffs(session_id, activity_id)
            .await
    }

    pub async fn fetch_visual_summary(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<crate::protocol::PublishedVisualSummary> {
        self.commands
            .fetch_visual_summary(session_id, visual_id)
            .await
    }

    pub async fn fetch_visual_still(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        self.commands
            .fetch_visual_still(session_id, visual_id)
            .await
    }

    pub async fn fetch_visual_document(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        self.commands
            .fetch_visual_document(session_id, visual_id)
            .await
    }

    pub async fn fetch_visual_asset(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
        content_hash: &str,
    ) -> Result<(String, Vec<u8>)> {
        self.commands
            .fetch_visual_asset(session_id, visual_id, content_hash)
            .await
    }

    pub async fn fetch_visual_export(
        &self,
        session_id: SessionId,
        visual_id: &crate::protocol::VisualId,
    ) -> Result<(String, Vec<u8>)> {
        self.commands
            .fetch_visual_export(session_id, visual_id)
            .await
    }

    /// Interrupts the Session and reports what the interrupt did: stopped work,
    /// or the undelivered Prompt it withdrew (ADR 0024).
    pub async fn interrupt_session_reporting_outcome(
        &self,
        session_id: SessionId,
    ) -> Result<InterruptOutcome> {
        self.commands
            .interrupt_session_reporting_outcome(session_id)
            .await
    }

    pub async fn read_session(&self, session_id: SessionId) -> Result<SessionSnapshot> {
        self.commands.read_session(session_id).await
    }

    pub async fn delete_session(&self, session_id: SessionId) -> Result<()> {
        self.commands.delete_session(session_id).await
    }

    pub async fn settle_session(
        &self,
        session_id: SessionId,
        settled: bool,
    ) -> Result<SessionSummary> {
        self.commands.settle_session(session_id, settled).await
    }

    /// Sets a Session's Icon to a user's choice from the Icon Catalog by
    /// name, refused where the Catalog does not carry it.
    pub async fn set_session_icon(
        &self,
        session_id: SessionId,
        icon: &str,
    ) -> Result<SessionSummary> {
        self.commands.set_session_icon(session_id, icon).await
    }

    /// Renames a Session to a Title the user wrote, refused where it is blank
    /// or runs past what a Title may carry.
    pub async fn set_session_title(
        &self,
        session_id: SessionId,
        title: &str,
    ) -> Result<SessionSummary> {
        self.commands.set_session_title(session_id, title).await
    }

    /// Moves a Session to another directory of its Server, refused — the
    /// Session left where it was — where the destination names no directory
    /// an Agent can work in, or the Session cannot Move now.
    pub async fn move_session(
        &self,
        session_id: SessionId,
        request: &MoveSessionRequest,
    ) -> Result<MoveOutcome> {
        self.commands.move_session(session_id, request).await
    }

    /// Whether the Session's Origin would derive a Title proposal for it.
    pub async fn session_title_proposal_offered(&self, session_id: SessionId) -> Result<bool> {
        self.commands
            .session_title_proposal_offered(session_id)
            .await
    }

    /// Derives a Title proposal from a Session's Prompts so far, changing
    /// nothing about the Session.
    pub async fn propose_session_title(&self, session_id: SessionId) -> Result<String> {
        self.commands.propose_session_title(session_id).await
    }

    /// Sets a Workspace's Icon to a user's own choice from the Icon Catalog by
    /// name, refused where the Catalog does not carry it or where this Origin's
    /// own server does not know the Workspace.
    pub async fn set_workspace_icon(&self, workspace_id: &WorkspaceId, icon: &str) -> Result<()> {
        self.commands.set_workspace_icon(workspace_id, icon).await
    }

    /// Sets a Workspace's Description to the user's own text, or clears it
    /// where the text is blank, on this Origin's own server.
    pub async fn set_workspace_description(
        &self,
        workspace_id: &WorkspaceId,
        path: Option<&std::path::Path>,
        description: &str,
    ) -> Result<()> {
        self.commands
            .set_workspace_description(workspace_id, path, description)
            .await
    }

    pub async fn view_session(
        &self,
        session_id: SessionId,
        request: ViewSessionRequest,
    ) -> Result<SessionSummary> {
        self.commands.view_session(session_id, request).await
    }

    pub async fn list_sessions(&self, workspace: Option<&Path>) -> Result<Vec<SessionListItem>> {
        self.commands.list_sessions(workspace).await
    }

    /// Every Workspace the Server this Origin names knows, as its Workspace
    /// Registry lists them, spelled in that Server's own paths.
    pub async fn list_workspaces(&self) -> Result<WorkspaceListing> {
        self.commands.list_workspaces().await
    }

    pub async fn list_models(&self) -> Result<ModelCatalog> {
        self.commands.list_models().await
    }

    pub async fn refresh_models(&self) -> Result<ModelCatalog> {
        self.commands.refresh_models().await
    }

    pub async fn list_skills(&self, request: SkillCatalogRequest) -> Result<SkillCatalog> {
        self.commands.list_skills(request).await
    }

    pub async fn refresh_skills(&self, request: SkillCatalogRequest) -> Result<SkillCatalog> {
        self.commands.refresh_skills(request).await
    }

    pub async fn attach_session(&self, session_id: SessionId) -> Result<SessionSubscription> {
        self.commands.attach_session(session_id).await
    }
}

pub async fn start_server(config: &ManagedClientConfig) -> Result<Health> {
    let baseline = launcher::StopBaseline::read(config);
    let mut deadline = tokio::time::Instant::now() + config.startup_timeout;
    launcher::ensure_server(config, &mut deadline, baseline, &|_| {})
        .await
        .map(|registration| registration.health)
}

/// Restarts the Channel's Server as a replacement: reads the configured
/// [`ServerEnvironmentSource`] while the old Server still serves, stops the
/// old Server with [`ShutdownReason::Replacement`] (recording no Manual stop,
/// so attached Clients follow and a Keeper launches none of its own), and
/// launches `config`'s Server executable at once, reporting each
/// [`RestartStage`] to `stages`.
pub async fn restart_server(
    config: &ManagedClientConfig,
    stages: impl Fn(RestartStage) + Send + Sync,
) -> Result<Health> {
    launcher::restart_server(config, &stages).await
}

pub async fn server_status(config: &ManagedClientConfig) -> Result<ServerStatus> {
    let health = match lifecycle::inspect_registration(config).await? {
        lifecycle::RegistrationInspection::Missing => return Ok(ServerStatus::Missing),
        lifecycle::RegistrationInspection::Live(registration) => registration.health,
        lifecycle::RegistrationInspection::Stale(reason) => {
            return Ok(ServerStatus::Stale(reason));
        }
        lifecycle::RegistrationInspection::Unreachable(reason) => {
            return Ok(ServerStatus::Unreachable(reason));
        }
    };
    Ok(match health.lifecycle {
        LifecycleState::Starting => ServerStatus::Starting(health),
        LifecycleState::Ready => ServerStatus::Ready(health),
        LifecycleState::Stopping => ServerStatus::Stopping(health),
        LifecycleState::Failed => ServerStatus::Failed(health),
        // A lifecycle only a newer Server knows reads as one not yet ready.
        LifecycleState::Unknown => ServerStatus::Starting(health),
    })
}

/// How this Channel's Server stands, as [`server_status`] says, and, where
/// it is ready, the administration of it: reached without starting a Server
/// where none runs, as a command that works on the data directory itself
/// where none does needs.
pub async fn running_administration(
    config: &ManagedClientConfig,
) -> Result<(ServerStatus, Option<Administration>)> {
    let registration = match lifecycle::inspect_registration(config).await? {
        lifecycle::RegistrationInspection::Live(registration) => registration,
        lifecycle::RegistrationInspection::Missing => return Ok((ServerStatus::Missing, None)),
        lifecycle::RegistrationInspection::Stale(reason) => {
            return Ok((ServerStatus::Stale(reason), None));
        }
        lifecycle::RegistrationInspection::Unreachable(reason) => {
            return Ok((ServerStatus::Unreachable(reason), None));
        }
    };
    let lifecycle::Registration { descriptor, health } = *registration;
    Ok(match health.lifecycle {
        LifecycleState::Ready => (
            ServerStatus::Ready(health),
            Some(Administration::new(
                loopback_http_client(),
                watch::channel(descriptor).1,
            )),
        ),
        LifecycleState::Starting | LifecycleState::Unknown => {
            (ServerStatus::Starting(health), None)
        }
        LifecycleState::Stopping => (ServerStatus::Stopping(health), None),
        LifecycleState::Failed => (ServerStatus::Failed(health), None),
    })
}

/// What came of a `shaman server stop`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServerStop {
    /// This Server was running, and has stopped.
    Stopped(Box<Health>),
    /// No Server was running: it had crashed, say. The stop is recorded all the
    /// same, so nothing launched before it serves the Channel in its place.
    NoneRunning,
}

/// Stops the Channel's Server. Where none answers and none holds the election
/// the stop still stands, recorded as a stopping Server would record it, so a
/// Keeper or a recovering client ready to launch another does not (ADR 0002).
/// One holding the election without answering may be on its way up, so it is
/// given until the stop's deadline to answer; one that never does is hung, and
/// no stop is recorded past the lock it holds.
pub async fn stop_server(config: &ManagedClientConfig) -> Result<ServerStop> {
    let held_until = tokio::time::Instant::now() + config.stop_timeout;
    loop {
        let not_stoppable = match lifecycle::inspect_registration(config).await? {
            lifecycle::RegistrationInspection::Live(registration) => {
                lifecycle::shutdown_registered_instance(
                    config,
                    &registration,
                    ShutdownReason::Manual,
                    tokio::time::Instant::now() + config.stop_timeout,
                )
                .await?;
                return Ok(ServerStop::Stopped(Box::new(registration.health)));
            }
            lifecycle::RegistrationInspection::Missing => {
                "cannot stop missing Shaman server".to_owned()
            }
            lifecycle::RegistrationInspection::Stale(reason) => {
                format!("cannot stop stale Shaman server registration: {reason}")
            }
            lifecycle::RegistrationInspection::Unreachable(reason) => {
                format!("cannot stop unreachable Shaman server: {reason}")
            }
        };
        let now = tokio::time::Instant::now();
        match crate::channel::stop_with_no_server(&config.runtime)? {
            crate::channel::StopWithNoServer::Recorded => return Ok(ServerStop::NoneRunning),
            crate::channel::StopWithNoServer::NoChannel => bail!(not_stoppable),
            crate::channel::StopWithNoServer::ServerHolds if now >= held_until => {
                bail!(not_stoppable)
            }
            crate::channel::StopWithNoServer::ServerHolds => {
                tokio::time::sleep_until((now + Duration::from_millis(25)).min(held_until)).await;
            }
        }
    }
}

impl Drop for ManagedClient {
    fn drop(&mut self) {
        if let Upkeep::Following(task) = &self.upkeep {
            task.abort();
        }
    }
}

/// An HTTP client for this machine's own loopback listeners — a Server's API,
/// its Broker. It never goes through a proxy: the system's HTTP proxy, which
/// a Server honours on its way to a Relay, has no business with loopback.
pub fn loopback_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("a loopback HTTP client needs nothing that can fail")
}
