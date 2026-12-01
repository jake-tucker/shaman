//! The runtime every ACP Provider runs on: a local program speaking the Agent Client Protocol
//! over its stdio (ADR 0092).
//!
//! Shaman speaks ACP v1 through a client of its own over `tokio` ([`transport`], [`wire`]) and
//! runs one process for each Session, in a process tree of its own whose working directory is
//! the Session's Execution Directory ([`session`]). Nothing here is particular to one ACP
//! Provider: what launches it, what it is called and what fixes a missing install are handed in
//! as an [`AcpProvider`], so every one runs on the same [`AcpRuntime`]. What a Provider says of
//! a session reaches the Transcript, Metering and Compaction through its [`projection`].

use std::{
    borrow::Cow,
    ffi::OsString,
    sync::{
        Arc, Mutex as StdMutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::time::{Duration, Instant};

use crate::{
    protocol::{
        AgentSelection, ManualCompaction, ModelAvailability, ModelDescriptor, ModelDetails,
        ModelId, ProviderId, ProviderKind, ProviderSource, ProviderUnavailability,
    },
    provider::{
        CacheLifetime, ErrandFuture, ProviderErrand, ProviderError, ProviderFuture,
        ProviderModelDiscovery, ProviderRuntime, ProviderSessionConnection, ProviderSessionRequest,
        harness::{self, HarnessSpec, ProcessRegistry},
    },
};

mod projection;
mod session;
mod transport;
mod wire;

#[cfg(test)]
pub(super) mod fake_provider;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod turn_tests;

/// How long a Provider has to answer `initialize`: long, since an `npx` or `uvx` launch may
/// fetch the Provider before it can answer at all.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a Provider has to answer a request that controls a session rather than runs a Turn:
/// `session/new`, `session/load`, `session/resume`, `session/set_*`.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an interrupted Turn's `session/prompt` has to settle after `session/cancel` before
/// the Provider's process is ended under it.
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a Turn still running as its Session stops has to settle after `session/cancel`.
const SHUTDOWN_CANCEL_TIMEOUT: Duration = Duration::from_millis(250);
/// How long a stopping Session's Provider has to answer `session/close`.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a Session's Provider has to answer `session/close` as the Server stops.
const SHUTDOWN_CLOSE_TIMEOUT: Duration = Duration::from_millis(250);
/// How long a verdict that the Provider is usable stands before it is asked of it again.
const AVAILABILITY_TTL: Duration = Duration::from_secs(300);

/// The Model Shaman offers for an ACP Provider that names none of its own.
const DEFAULT_MODEL_ID: &str = "default";

/// One ACP Provider as Shaman launches it: its Provider ID, the name the user reads, and the
/// program, arguments and environment that start it speaking ACP over its stdio.
#[derive(Clone)]
pub struct AcpProvider {
    id: ProviderId,
    /// Where it comes from, which says whether it is on where nothing pins it.
    source: ProviderSource,
    display_name: String,
    command: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    install_fix: Cow<'static, str>,
}

/// Names the environment's variables and never their values, which may be secrets that must
/// reach no Log (ADR 0067).
impl std::fmt::Debug for AcpProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpProvider")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("display_name", &self.display_name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &harness::EnvNames(&self.env))
            .field("install_fix", &self.install_fix)
            .finish()
    }
}

impl AcpProvider {
    pub fn new(
        id: ProviderId,
        source: ProviderSource,
        display_name: impl Into<String>,
        command: impl Into<OsString>,
    ) -> Self {
        let display_name = display_name.into();
        let install_fix = Cow::Owned(format!(
            "install {display_name}, or correct the command Shaman launches it with"
        ));
        Self {
            id,
            source,
            display_name,
            command: command.into(),
            args: Vec::new(),
            env: Vec::new(),
            install_fix,
        }
    }

    pub fn with_args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Variables set, literally, over the environment the Provider inherits from the Server.
    pub fn with_env(
        mut self,
        env: impl IntoIterator<Item = (impl Into<OsString>, impl Into<OsString>)>,
    ) -> Self {
        self.env = env
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        self
    }

    /// Whether this launches as `other` does: the same Provider from the same source, started
    /// by the same program with the same arguments and environment and told the same fix. The
    /// name a reader knows it by is no part of that, so a
    /// [`ProviderRegistry`](super::ProviderRegistry) renames a Provider without relaunching it.
    pub fn launches_as(&self, other: &Self) -> bool {
        self.id == other.id
            && self.source == other.source
            && self.command == other.command
            && self.args == other.args
            && self.env == other.env
            && self.install_fix == other.install_fix
    }

    pub fn id(&self) -> &ProviderId {
        &self.id
    }

    pub fn source(&self) -> ProviderSource {
        self.source
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// What the user does when the command is not there to launch, which depends on where the
    /// Provider is installed from.
    pub fn with_install_fix(mut self, install_fix: impl Into<Cow<'static, str>>) -> Self {
        self.install_fix = install_fix.into();
        self
    }

    /// The process launching this Provider in `cwd` runs.
    fn harness(&self, cwd: Option<std::path::PathBuf>) -> HarnessSpec {
        HarnessSpec {
            executable: self.command.clone(),
            args: self.args.clone(),
            name: self.display_name.clone(),
            cwd,
            env: self.env.clone(),
            install_fix: self.install_fix.clone(),
        }
    }
}

/// How long an ACP Provider has to do each thing Shaman asks of it. Every bound is injectable,
/// so a test runs at millisecond scale.
#[derive(Clone, Copy, Debug)]
struct AcpTimings {
    initialize: Duration,
    control: Duration,
    interrupt: Duration,
    shutdown_cancel: Duration,
    close: Duration,
    shutdown_close: Duration,
}

impl Default for AcpTimings {
    fn default() -> Self {
        Self {
            initialize: INITIALIZE_TIMEOUT,
            control: CONTROL_TIMEOUT,
            interrupt: INTERRUPT_TIMEOUT,
            shutdown_cancel: SHUTDOWN_CANCEL_TIMEOUT,
            close: CLOSE_TIMEOUT,
            shutdown_close: SHUTDOWN_CLOSE_TIMEOUT,
        }
    }
}

/// The standing verdict that a Provider is usable: a clean one keeps for a TTL, so catalog reads in
/// quick succession launch it once between them, and stops standing the moment the Provider asks
/// for sign-in. A Provider found unusable is never kept so: the user is expected to be fixing it.
struct Availability {
    ttl: Duration,
    usable_until: StdMutex<Option<Instant>>,
}

impl Availability {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            usable_until: StdMutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.usable_until
            .lock()
            .expect("ACP availability lock is not poisoned")
    }

    fn stands(&self) -> bool {
        self.lock().is_some_and(|until| Instant::now() < until)
    }

    fn record_usable(&self) {
        *self.lock() = Some(Instant::now() + self.ttl);
    }

    /// The verdict no longer stands: the next catalog read asks the Provider again.
    fn forget(&self) {
        *self.lock() = None;
    }
}

/// The runtime one ACP Provider runs on, launching one process for each of its Sessions.
#[derive(Clone)]
pub struct AcpRuntime {
    provider: Arc<AcpProvider>,
    processes: ProcessRegistry,
    timings: AcpTimings,
    availability: Arc<Availability>,
    /// Whether the Provider takes a Prompt's images, as its last handshake said: until one
    /// says so, it is taken to take none.
    image_attachments: Arc<AtomicBool>,
    /// Set as the runtime stops, so a Session stopping with it says goodbye in a hurry.
    stopping: Arc<AtomicBool>,
    /// Every Session this runtime started that may still be running, told goodbye as it stops.
    live: Arc<StdMutex<Vec<Weak<session::SessionCore>>>>,
}

impl AcpRuntime {
    pub fn new(provider: AcpProvider) -> Self {
        let processes = ProcessRegistry::new(provider.display_name.clone());
        Self {
            provider: Arc::new(provider),
            processes,
            timings: AcpTimings::default(),
            availability: Arc::new(Availability::new(AVAILABILITY_TTL)),
            image_attachments: Arc::new(AtomicBool::new(false)),
            stopping: Arc::new(AtomicBool::new(false)),
            live: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    /// Bounds how long the Provider has to answer `initialize`.
    pub fn with_initialize_timeout(mut self, bound: Duration) -> Self {
        self.timings.initialize = bound;
        self
    }

    /// Bounds how long the Provider has to answer a request controlling a session.
    pub fn with_control_timeout(mut self, bound: Duration) -> Self {
        self.timings.control = bound;
        self
    }

    /// Bounds how long an interrupted Turn has to settle before its process is ended under it.
    pub fn with_interrupt_timeout(mut self, bound: Duration) -> Self {
        self.timings.interrupt = bound;
        self
    }

    /// Bounds how long a Turn running as its Session stops has to settle.
    pub fn with_shutdown_cancel_timeout(mut self, bound: Duration) -> Self {
        self.timings.shutdown_cancel = bound;
        self
    }

    /// Bounds how long the Provider has to answer `session/close`, and how long as the Server
    /// stops.
    pub fn with_close_timeouts(mut self, close: Duration, shutdown_close: Duration) -> Self {
        self.timings.close = close;
        self.timings.shutdown_close = shutdown_close;
        self
    }

    /// Bounds how long a verdict that the Provider is usable stands.
    pub fn with_availability_ttl(mut self, ttl: Duration) -> Self {
        self.availability = Arc::new(Availability::new(ttl));
        self
    }

    /// Bounds how long a stopping Provider process may exit on its own before it is ended.
    pub fn with_process_exit_grace(mut self, exit_grace: Duration) -> Self {
        self.processes.set_exit_grace(exit_grace);
        self
    }

    fn remember(&self, core: &Arc<session::SessionCore>) {
        let mut live = self
            .live
            .lock()
            .expect("ACP live Session lock is not poisoned");
        live.retain(|core| core.strong_count() > 0);
        live.push(Arc::downgrade(core));
    }
}

/// The one Model an ACP Provider is offered under until it names its own.
fn default_model(provider: &ProviderId) -> ModelDescriptor {
    ModelDescriptor {
        provider: provider.clone(),
        id: ModelId::new(DEFAULT_MODEL_ID),
        display_name: "Default".to_owned(),
        description: String::new(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: Vec::new(),
        details: ModelDetails::default(),
    }
}

fn default_selection(provider: &ProviderId) -> AgentSelection {
    AgentSelection {
        provider: provider.clone(),
        model: ModelId::new(DEFAULT_MODEL_ID),
        options: Vec::new(),
    }
}

/// Takes every process a runtime launched down as its stop is let go of, however that happens.
struct TerminateAllOnDrop<'a>(&'a ProcessRegistry);

impl Drop for TerminateAllOnDrop<'_> {
    fn drop(&mut self) {
        self.0.terminate_all();
    }
}

impl ProviderRuntime for AcpRuntime {
    fn provider_id(&self) -> ProviderId {
        self.provider.id.clone()
    }

    fn display_name(&self) -> &str {
        &self.provider.display_name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Acp
    }

    fn source(&self) -> ProviderSource {
        self.provider.source
    }

    // ACP v1 runs one `session/prompt` at a time and offers nothing to steer it with.
    fn supports_steer(&self) -> bool {
        false
    }

    // As the Provider's `promptCapabilities.image` says. A Prompt carrying an image to one that
    // takes none is refused rather than sent without it.
    fn supports_image_attachments(&self) -> bool {
        self.image_attachments.load(Ordering::Acquire)
    }

    // ACP v1 offers no way to ask for a compaction: a Provider's own is only observed.
    fn manual_compaction(&self) -> ManualCompaction {
        ManualCompaction::Unsupported
    }

    // Nor does it say anything of a Prompt Cache's lifetime.
    fn cache_lifetime(&self) -> CacheLifetime {
        CacheLifetime::None
    }

    fn launches_a_process_per_session(&self) -> bool {
        true
    }

    /// Checks the Provider launches and speaks Shaman's protocol, where no verdict that it does
    /// still stands, and offers the one Model it runs as it chooses.
    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async move {
            if !self.availability.stands() {
                let capabilities =
                    session::probe(&self.provider, self.processes.clone(), self.timings).await?;
                self.image_attachments
                    .store(capabilities.prompt_capabilities.image, Ordering::Release);
                self.availability.record_usable();
            }
            Ok(ProviderModelDiscovery::new(vec![default_model(
                &self.provider.id,
            )]))
        })
    }

    fn start_session(
        &self,
        request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        Box::pin(async move {
            self.processes.refuse_if_shutting_down()?;
            let (core, connection) = session::start(session::SessionStart {
                provider: self.provider.clone(),
                processes: self.processes.clone(),
                timings: self.timings,
                stopping: self.stopping.clone(),
                availability: self.availability.clone(),
                image_attachments: self.image_attachments.clone(),
                request,
            })
            .await?;
            self.remember(&core);
            Ok(connection)
        })
    }

    fn run_errand(&self, errand: ProviderErrand) -> ErrandFuture<'_> {
        let _ = errand;
        let name = self.provider.display_name.clone();
        Box::pin(
            async move { Err(ProviderError::new(format!("{name} runs no errands yet")).into()) },
        )
    }

    fn errand_selection(&self) -> Option<AgentSelection> {
        None
    }

    /// Says goodbye to every Session still running, each in a hurry, then stops every process.
    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            self.stopping.store(true, Ordering::Release);
            let _forced = TerminateAllOnDrop(&self.processes);
            let live = self
                .live
                .lock()
                .expect("ACP live Session lock is not poisoned")
                .drain(..)
                .filter_map(|core| core.upgrade())
                .collect::<Vec<_>>();
            futures_util::future::join_all(live.iter().map(|core| core.say_goodbye())).await;
            self.processes.shutdown().await
        })
    }
}

/// What fixes a Provider that would not let Shaman in.
fn sign_in_fix(name: &str) -> String {
    format!("sign in to {name} outside Shaman, then try again")
}

/// A failure the Provider answered a setup request with, classified where its code says more.
fn setup_failure(name: &str, doing: &str, failure: transport::RpcFailure) -> ProviderError {
    let code = failure.code();
    let error = failure.into_error();
    let message = format!("{name} could not {doing}: {error}");
    let error = error.reworded(message);
    if code == Some(wire::AUTH_REQUIRED) {
        return error.mark_unavailable(ProviderUnavailability::NotSignedIn, sign_in_fix(name));
    }
    error
}
