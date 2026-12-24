//! The runtime every ACP Provider runs on: a local program speaking the Agent Client Protocol
//! over its stdio (ADR 0092).
//!
//! Shaman speaks ACP v1 through a client of its own over `tokio` ([`transport`], [`wire`]) and
//! runs one process for each Session, in a process tree of its own whose working directory is
//! the Session's Execution Directory ([`session`]). Nothing here is particular to one ACP
//! Provider: what launches it, what it is called and what fixes a missing install are handed in
//! as an [`AcpProvider`], so every one runs on the same [`AcpRuntime`]. What a Provider says of
//! a session reaches the Transcript, Metering and Compaction through its [`projection`]; what it
//! offers of Models and options reaches the Model Catalog through its [`catalog`] mapping; what it
//! asks permission for is governed by Shaman's own posture for it ([`permission`], ADR 0093); and
//! what it asks the user through form elicitation surfaces as Questionnaires ([`elicitation`]).
//! Each session is handed the Broker, and its Agent told of it, through [`broker`].

use std::{
    borrow::Cow,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::{
    sync::broadcast,
    time::{Duration, Instant},
};

use crate::{
    pricing::PricingSource,
    protocol::{
        AgentSelection, ManualCompaction, ModelId, ProviderId, ProviderKind, ProviderSource,
        ProviderUnavailability, SkillCatalog,
    },
    provider::{
        CacheLifetime, ErrandFuture, ProviderErrand, ProviderError, ProviderFuture,
        ProviderModelDiscovery, ProviderRuntime, ProviderSessionConnection, ProviderSessionRequest,
        harness::{self, HarnessSpec, ProcessRegistry},
    },
};

mod broker;
mod catalog;
mod elicitation;
mod errand;
mod estimate;
mod memory;
mod permission;
mod projection;
mod selection;
mod session;
mod skills;
mod transport;
mod wire;

#[cfg(test)]
mod broker_tests;
#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod elicitation_tests;
#[cfg(test)]
mod errand_tests;
#[cfg(test)]
pub(super) mod fake_provider;
#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod server_tests;
#[cfg(test)]
mod skill_tests;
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
    /// What signs the user in to it outside Shaman, where a curated word on it is known: told
    /// ahead of whatever the Provider itself says of signing in.
    sign_in_fix: Option<Cow<'static, str>>,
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
            .field("sign_in_fix", &self.sign_in_fix)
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
        let command = command.into();
        let install_fix = Cow::Owned(install_fix(&display_name, &command));
        Self {
            id,
            source,
            display_name,
            command,
            args: Vec::new(),
            env: Vec::new(),
            install_fix,
            sign_in_fix: None,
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
    /// Two programs each named by a path are compared as paths, so two spellings of one, as
    /// `C:\bin/x` and `C:\bin\x` on Windows, are the same program; a bare name, looked for on
    /// `PATH`, is never the same as a path, `agent/` included.
    pub fn launches_as(&self, other: &Self) -> bool {
        self.id == other.id
            && self.source == other.source
            && same_program(&self.command, &other.command)
            && self.args == other.args
            && self.env == other.env
            && self.install_fix == other.install_fix
            && self.sign_in_fix == other.sign_in_fix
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

    /// The program that launches it.
    pub fn command(&self) -> &std::ffi::OsStr {
        &self.command
    }

    /// How it is launched, as a read-only surface tells it: the names of the variables set
    /// over its environment, and never their values.
    pub fn outline(&self) -> crate::protocol::AcpLaunchOutline {
        crate::protocol::AcpLaunchOutline {
            command: self.command.to_string_lossy().into_owned(),
            args: self
                .args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            env: self
                .env
                .iter()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn args(&self) -> &[OsString] {
        &self.args
    }

    /// The variables set over the environment it inherits, values included: never for a Log.
    #[cfg(test)]
    pub(crate) fn env(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    /// What the user does when the command is not there to launch, which depends on where the
    /// Provider is installed from.
    pub fn with_install_fix(mut self, install_fix: impl Into<Cow<'static, str>>) -> Self {
        self.install_fix = install_fix.into();
        self
    }

    /// What signs the user in to the Provider outside Shaman, told ahead of whatever the Provider
    /// itself says of signing in.
    pub fn with_sign_in_fix(mut self, sign_in_fix: impl Into<Cow<'static, str>>) -> Self {
        self.sign_in_fix = Some(sign_in_fix.into());
        self
    }

    /// What the user reads to sign in to the Provider, which Shaman never does itself: the
    /// curated word on it where there is one, else what the Provider says of a way to sign in,
    /// else a plain direction to.
    fn sign_in_guidance(&self, methods: &[wire::AuthMethod]) -> String {
        if let Some(fix) = &self.sign_in_fix {
            return fix.clone().into_owned();
        }
        let name = &self.display_name;
        methods
            .iter()
            .find_map(|method| {
                let description = method.description.as_deref()?.trim();
                (!description.is_empty()).then(|| {
                    let description = description.trim_end_matches('.');
                    format!("sign in to {name} outside Shaman ({description}), then try again")
                })
            })
            .unwrap_or_else(|| sign_in_fix(name))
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

/// What the user does where the command launching `name` is not there to launch: install the
/// toolchain an `npx` or `uvx` launch runs through, or else the Provider itself. Plain text, which
/// every Client shows as it is.
/// Whether `one` and `other` name the same program: as paths where both hold a separator, and
/// as they are spelled otherwise, since a name without one is looked for on `PATH`.
fn same_program(one: &std::ffi::OsStr, other: &std::ffi::OsStr) -> bool {
    let is_path = |command: &std::ffi::OsStr| {
        command
            .to_string_lossy()
            .chars()
            .any(std::path::is_separator)
    };
    if is_path(one) && is_path(other) {
        std::path::Path::new(one) == std::path::Path::new(other)
    } else {
        one == other
    }
}

fn install_fix(name: &str, command: &OsString) -> String {
    toolchain_install_fix(name, command).unwrap_or_else(|| {
        format!("install {name}, or correct the command Shaman launches it with")
    })
}

/// What installs the toolchain `command` launches `name` through, where it is `npx` or `uvx`,
/// which Shaman never installs itself.
pub(crate) fn toolchain_install_fix(name: &str, command: &std::ffi::OsStr) -> Option<String> {
    let program = std::path::Path::new(command)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match program.as_str() {
        "npx" => Some(format!(
            "install Node.js, which provides npx, so Shaman can launch {name}"
        )),
        "uvx" => Some(format!(
            "install uv, which provides uvx, so Shaman can launch {name}"
        )),
        _ => None,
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
    /// The directory of Shaman's own the catalog probe launches the Provider in, a Server's
    /// `acp-probe`; none for a runtime built outside a Server, whose every probe runs in a fresh
    /// temporary directory instead.
    probe_directory: Option<Arc<PathBuf>>,
    /// What the last clean probe answered, served while its verdict stands.
    probed: Arc<StdMutex<Option<ProviderModelDiscovery>>>,
    /// What is kept of each Shaman Session across its processes, for its life on this Server.
    memory: memory::SessionMemory,
    /// Where what a Session learns of its Models is announced.
    learned: broadcast::Sender<ProviderModelDiscovery>,
    /// How a Provider reaching MCP servers only over stdio launches `__broker-stdio`: Shaman's own
    /// executable, unless a test stands another in.
    broker_stdio: Option<broker::BrokerStdio>,
    /// Where the Provider's Skills are found, which Shaman reads for it (ADR 0014).
    skills: skills::SkillPlaces,
    /// How a Cost the Provider does not report is estimated: by nothing for a runtime built
    /// without rates, whose unreported Costs stay unknown.
    estimator: estimate::CostEstimator,
}

impl AcpRuntime {
    pub fn new(provider: AcpProvider) -> Self {
        let processes = ProcessRegistry::new(provider.display_name.clone());
        let skills = skills::SkillPlaces::new(provider.id.clone(), dirs::home_dir());
        Self {
            provider: Arc::new(provider),
            processes,
            timings: AcpTimings::default(),
            availability: Arc::new(Availability::new(AVAILABILITY_TTL)),
            image_attachments: Arc::new(AtomicBool::new(false)),
            stopping: Arc::new(AtomicBool::new(false)),
            live: Arc::new(StdMutex::new(Vec::new())),
            probe_directory: None,
            probed: Arc::new(StdMutex::new(None)),
            memory: memory::SessionMemory::default(),
            learned: broadcast::channel(LEARNED_BACKLOG).0,
            broker_stdio: broker::BrokerStdio::shaman(),
            skills,
            estimator: estimate::CostEstimator::default(),
        }
    }

    /// Estimates each Cost the Provider does not report from `pricing`, at the rates of the
    /// Model's maker, until it reports one ([`estimate`]).
    pub fn with_pricing_source(mut self, pricing: Arc<PricingSource>) -> Self {
        self.estimator = estimate::CostEstimator::from(pricing);
        self
    }

    /// Reads the user's Skills under `home` rather than the user's own home.
    #[cfg(test)]
    pub(super) fn with_skill_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.skills = skills::SkillPlaces::new(self.provider.id.clone(), Some(home.into()));
        self
    }

    /// Has a Provider reaching MCP servers only over stdio launch `__broker-stdio` as `program`
    /// run with `args` does, in place of Shaman's own executable: for a test, whose executable
    /// is no Shaman.
    pub fn with_broker_stdio(
        mut self,
        program: impl Into<OsString>,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        self.broker_stdio = Some(broker::BrokerStdio::new(
            program.into(),
            args.into_iter().map(Into::into).collect(),
        ));
        self
    }

    /// Asks the Provider about itself under `directory`, one of Shaman's own: a Server's is
    /// `acp-probe` under its data directory. Each Provider is asked in a directory of its own
    /// there, emptied before every probe.
    pub fn with_probe_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.probe_directory = Some(Arc::new(directory.into()));
        self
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

    // ACP v1 fixes a session's `cwd` as it opens and offers no way to change it, so a Session
    // stays in the directory it began in (ADR 0059).
    fn supports_move(&self) -> bool {
        false
    }

    // ACP v1 reports no native Subagents of its own to Shaman (ADR 0092), so steer its Agent
    // toward the Broker's `spawn_subagent`.
    fn reports_native_subagents(&self) -> bool {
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

    // Asking it what it offers launches it, so it is asked only as a client reads the catalog.
    fn discovers_when_read(&self) -> bool {
        true
    }

    /// Finds the command launching the Provider without launching anything, then, where no
    /// verdict that it is usable still stands, launches it to open a session in an empty
    /// directory of Shaman's own, which says whether it starts, speaks Shaman's protocol and lets
    /// Shaman in, and what Models and options it offers. Only a clean verdict stands, for the
    /// TTL: a Provider found unusable, or naming no Model, is asked again next time.
    ///
    /// The Models are those the session offers, every option on the one it runs and the
    /// session's own on the rest ([`catalog::Surface::catalog`]). A Provider offering none is
    /// offered under one stand-in Model carrying every option, which the catalog never lets
    /// replace real Models it holds.
    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async move {
            harness::find_installed(&self.provider.harness(None))?;
            if self.availability.stands()
                && let Some(probed) = self
                    .probed
                    .lock()
                    .expect("ACP probe lock is not poisoned")
                    .clone()
            {
                return Ok(probed);
            }
            let directory =
                ProbeDirectory::empty(self.probe_directory.as_deref(), &self.provider.id)?;
            let probed = session::probe(
                &self.provider,
                self.processes.clone(),
                self.timings,
                directory.path(),
            )
            .await?;
            self.image_attachments.store(
                probed.capabilities.prompt_capabilities.image,
                Ordering::Release,
            );
            let surface = catalog::Surface::from_setup(&probed.setup);
            let models = surface.probed_catalog(&self.provider.id);
            if models.is_empty() {
                // Only a stand-in: not a verdict to keep, since a Provider may name no Model only
                // for a moment as it starts. The next catalog read asks again.
                self.availability.forget();
                return Ok(ProviderModelDiscovery::new(vec![
                    surface.stand_in(&self.provider.id, DEFAULT_MODEL_ID),
                ])
                .standing_in());
            }
            let discovery = ProviderModelDiscovery::new(models)
                .knowing_fully(surface.fully_known_model().into_iter().collect());
            *self.probed.lock().expect("ACP probe lock is not poisoned") = Some(discovery.clone());
            self.availability.record_usable();
            Ok(discovery)
        })
    }

    /// The Skills of `.agents/skills`, which ACP itself offers no way to discover: read afresh
    /// from the disk, so a refresh needs nothing more. `available_commands_update` mixes a
    /// Provider's slash commands with whatever else it offers, and is no Skill Catalog.
    fn skill_catalog(&self, execution_directory: &Path) -> ProviderFuture<'_, SkillCatalog> {
        let skills = self.skills.clone();
        let execution_directory = execution_directory.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || skills.catalog(&execution_directory))
                .await
                .map_err(|error| {
                    ProviderError::new(format!("could not read the skills of a directory: {error}"))
                })
        })
    }

    fn subscribe_learned_models(&self) -> Option<broadcast::Receiver<ProviderModelDiscovery>> {
        Some(self.learned.subscribe())
    }

    fn forget_session(&self, session_id: crate::protocol::SessionId) {
        self.memory.forget(session_id);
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
                memory: self.memory.clone(),
                learned: self.learned.clone(),
                broker_stdio: self.broker_stdio.clone(),
                skills: self.skills.clone(),
                estimator: self.estimator.clone(),
                request,
            })
            .await?;
            self.remember(&core);
            Ok(connection)
        })
    }

    /// Runs the Errand on a process and session of its own, discarded as it ends, with no Broker
    /// and everything it asks permission for declined ([`errand`]).
    fn run_errand(&self, errand: ProviderErrand) -> ErrandFuture<'_> {
        Box::pin(async move {
            self.processes.refuse_if_shutting_down()?;
            errand::run(
                errand::ErrandStart {
                    provider: &self.provider,
                    processes: self.processes.clone(),
                    timings: self.timings,
                    learned: self.learned.clone(),
                    estimator: &self.estimator,
                },
                errand,
            )
            .await
        })
    }

    // An ACP Provider names no Model cheaper than its default, so its Errands run at that,
    // as `derivation.errand` following the Session's Provider takes it.
    fn errand_selection(&self) -> Option<AgentSelection> {
        None
    }

    /// Every Session stopping from now on says goodbye in a hurry, with the Server.
    fn server_stopping(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    /// Says goodbye to every Session still running, each in a hurry, then stops every process.
    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            self.server_stopping();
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

/// The empty directory one probe runs in: a Provider's own under the runtime's probe directory,
/// emptied first, or a temporary one, removed as the probe ends.
enum ProbeDirectory {
    Kept(PathBuf),
    Temporary(tempfile::TempDir),
}

impl ProbeDirectory {
    fn empty(under: Option<&PathBuf>, provider: &ProviderId) -> Result<Self, ProviderError> {
        let unusable = |error: std::io::Error| {
            ProviderError::new(format!(
                "could not make an empty directory to ask {provider} about itself in: {error}"
            ))
        };
        let Some(under) = under else {
            return tempfile::tempdir().map(Self::Temporary).map_err(unusable);
        };
        let directory = under.join(provider.as_str());
        match std::fs::remove_dir_all(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(unusable(error)),
        }
        std::fs::create_dir_all(&directory).map_err(unusable)?;
        Ok(Self::Kept(directory))
    }

    fn path(&self) -> &std::path::Path {
        match self {
            Self::Kept(directory) => directory,
            Self::Temporary(directory) => directory.path(),
        }
    }
}

/// How many things Sessions learned of their Models may wait on the catalog taking them in.
const LEARNED_BACKLOG: usize = 64;

/// What fixes a Provider that would not let Shaman in.
fn sign_in_fix(name: &str) -> String {
    format!("sign in to {name} outside Shaman, then try again")
}

/// A failure the Provider answered a setup request with, classified where its code says more:
/// one asking for sign-in leaves the Provider unusable until the user signs in as `sign_in`
/// says, and any other is the Provider's own failure, carried as it said it.
fn setup_failure(
    sign_in: &session::SignIn,
    doing: &str,
    failure: transport::RpcFailure,
) -> ProviderError {
    let code = failure.code();
    let error = failure.into_error();
    let message = format!("{} could not {doing}: {error}", sign_in.name);
    let error = error.reworded(message);
    if code == Some(wire::AUTH_REQUIRED) {
        return error.mark_unavailable(ProviderUnavailability::NotSignedIn, sign_in.fix.clone());
    }
    error
}
