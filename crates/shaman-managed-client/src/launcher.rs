//! Detached process launching and authenticated readiness.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
};

use anyhow::{Context, Result, anyhow};

use shaman_client_model::another_release::AnotherRelease;
use shaman_private_files::protect_current_user_file;

use crate::{
    build_identity,
    channel::LastStop,
    protocol::{LifecycleState, PROTOCOL_VERSION, ShutdownReason},
};

use super::{
    ManagedClientConfig,
    lifecycle::{self, Registration},
};

const SERVER_LOG_FILE: &str = "server.log";
const SERVER_LOG_TAIL_BYTES: u64 = 8 * 1024;

/// The Manual stop a client follows: the Channel's last, read once as the
/// client first sets out to reach a server and held to for as long as it
/// goes on reaching one — through every probe, launch, stream it opens and
/// recovery it attempts — so that a stop recorded at any point after is
/// final for it. A Manual stop is final for every server launched before it
/// (ADR 0002), and for the clients that launched or were on their way to
/// one: they leave as clients attached to the stopped server do, rather
/// than launching again, which would take the newer stop for their own and
/// undo it. It holds none where the record could not be read, when no stop
/// can be told apart from the one followed, and none ends the client.
#[derive(Clone, Copy, Debug)]
pub(super) struct StopBaseline(Option<LastStop>);

impl StopBaseline {
    pub(super) fn read(config: &ManagedClientConfig) -> Self {
        Self(
            config
                .runtime
                .last_stop()
                .inspect_err(|error| {
                    tracing::warn!("could not read the channel's last manual stop: {error}");
                })
                .ok(),
        )
    }

    /// The stop this baseline holds to, where the record could be read.
    pub(super) fn followed(self) -> Option<LastStop> {
        self.0
    }

    /// The instance whose Manual stop has been recorded since this
    /// baseline, if one has; a record that cannot be read now says nothing.
    pub(super) fn stopped_since(self, config: &ManagedClientConfig) -> Option<uuid::Uuid> {
        self.0?.superseded_by(config.runtime.last_stop().ok()?)
    }

    /// Fails with [`StoppedDuringLaunch`] where a Manual stop has been
    /// recorded since this baseline.
    pub(super) fn ensure_not_stopped(self, config: &ManagedClientConfig) -> Result<()> {
        match self.stopped_since(config) {
            Some(instance_id) => {
                tracing::info!(%instance_id, "the channel was stopped while this client launched");
                Err(StoppedDuringLaunch { instance_id }.into())
            }
            None => Ok(()),
        }
    }
}

/// Spawns the configured detached Server with `resolved_environment`, mapping
/// spawn failures into a [`StartupError`] with [`StartupFailure::Unlaunchable`].
fn spawn_server_or_startup_error(
    config: &ManagedClientConfig,
    baseline: StopBaseline,
    resolved_environment: &[(OsString, OsString)],
) -> Result<LaunchedServer> {
    spawn_detached(config, baseline.0, resolved_environment).map_err(|spawn_error| {
        startup_error(
            config,
            StartupFailure::Unlaunchable,
            &format!("could not launch the detached Shaman server: {spawn_error:#}"),
        )
    })
}

/// Reads the configured [`crate::ServerEnvironmentSource`] once for a Server
/// launch or replacement, reporting [`ConnectStage::ReadingEnvironment`] first,
/// resetting `deadline` so the startup timeout counts from after the read, and
/// re-checking `baseline` in case a Manual stop landed while the read ran.
async fn read_environment_for_launch(
    config: &ManagedClientConfig,
    deadline: &mut tokio::time::Instant,
    baseline: StopBaseline,
    stages: Stages<'_>,
) -> Result<Vec<(OsString, OsString)>> {
    let Some(source) = &config.server_environment_source else {
        return Ok(Vec::new());
    };
    stages(ConnectStage::ReadingEnvironment);
    let environment = source.0.read().await;
    *deadline = tokio::time::Instant::now() + config.startup_timeout;
    baseline.ensure_not_stopped(config)?;
    Ok(environment)
}

pub(super) async fn ensure_server(
    config: &ManagedClientConfig,
    deadline: &mut tokio::time::Instant,
    baseline: StopBaseline,
    stages: Stages<'_>,
) -> Result<Registration> {
    let launching_build_identity = build_identity::for_executable(&config.server_executable)
        .map_err(|error| {
            startup_error(
                config,
                StartupFailure::Unidentified,
                &format!("could not identify the Shaman server executable: {error:#}"),
            )
        })?;
    // Launching a Server and replacing one of another build are one stage: a Server is being
    // started.
    let mut starting = false;
    let mut report_starting = || {
        if !std::mem::replace(&mut starting, true) {
            stages(ConnectStage::Starting);
        }
    };
    let mut resolved_environment: Option<Vec<(OsString, OsString)>> = None;
    let mut spawned = None;
    let mut registration_seen = false;
    let mut awaiting_election = false;
    let mut poll_interval = config.initial_readiness_interval;
    if tokio::time::Instant::now() >= *deadline {
        return Err(startup_error(
            config,
            StartupFailure::TimedOut,
            &format!(
                "detached Shaman server did not become ready within {:?}",
                config.startup_timeout
            ),
        ));
    }
    loop {
        let probe_deadline =
            (tokio::time::Instant::now() + config.health_check_timeout).min(*deadline);
        let probe_result =
            match tokio::time::timeout_at(probe_deadline, lifecycle::probe(config)).await {
                Ok(result) => result,
                Err(_) if tokio::time::Instant::now() >= *deadline => {
                    return Err(startup_error(
                        config,
                        StartupFailure::TimedOut,
                        &format!(
                            "detached Shaman server did not become ready within {:?}",
                            config.startup_timeout
                        ),
                    ));
                }
                Err(_) => Err(anyhow!("authenticated health check timed out")),
            };
        // Whatever the probe found — a server ready to attach to, one of
        // another build to replace, or none, so one to launch — a Manual stop
        // recorded since the baseline is final for this launch and decides
        // first: it neither attaches past the stop, nor replaces a server
        // its user started again since, nor launches one.
        baseline.ensure_not_stopped(config)?;
        let error = match probe_result {
            Ok(registration) => match registration.health.lifecycle {
                LifecycleState::Ready
                    if registration.health.build_identity != launching_build_identity
                        || config.replace_instance_id == Some(registration.health.instance_id) =>
                {
                    let _ = spawned.take();
                    registration_seen = true;
                    // Order: read, stop, launch — read the shell's environment while
                    // the old Server still serves so the Channel is not left empty
                    // while a profile runs.
                    if resolved_environment.is_none() {
                        resolved_environment = Some(
                            read_environment_for_launch(config, deadline, baseline, stages).await?,
                        );
                    }
                    report_starting();
                    lifecycle::shutdown_registered_instance(
                        config,
                        &registration,
                        ShutdownReason::Replacement,
                        *deadline,
                    )
                    .await?;
                    baseline.ensure_not_stopped(config)?;
                    // Launch the replacement at once so the Channel is not left empty
                    // for an attached Client or Keeper.
                    spawned = Some(spawn_server_or_startup_error(
                        config,
                        baseline,
                        resolved_environment.as_deref().unwrap_or(&[]),
                    )?);
                    anyhow!("registered Shaman server is being replaced")
                }
                LifecycleState::Ready
                    if registration.health.protocol_version != PROTOCOL_VERSION =>
                {
                    // The Server is of the build on disk, so this client is the one left behind:
                    // its own executable was replaced since it started.
                    let release = AnotherRelease::between(
                        Some(&launching_build_identity),
                        &registration.health.identity,
                    );
                    tracing::error!(
                        server_protocol_version = registration.health.protocol_version,
                        client_protocol_version = PROTOCOL_VERSION,
                        ?release,
                        "the registered Shaman server is of the build this client launches, and speaks another wire"
                    );
                    return Err(StartupError {
                        failure: StartupFailure::WireDiffers,
                        message: release.in_a_terminal().to_owned(),
                        another_release: Some(release),
                    }
                    .into());
                }
                LifecycleState::Ready => return Ok(registration),
                LifecycleState::Starting => {
                    anyhow!("registered Shaman server is still starting")
                }
                LifecycleState::Stopping => anyhow!("registered Shaman server is stopping"),
                LifecycleState::Failed => {
                    return Err(startup_error(
                        config,
                        StartupFailure::ReportedFailed,
                        "registered Shaman server reported failed startup",
                    ));
                }
                LifecycleState::Unknown => {
                    anyhow!("registered Shaman server stands in a state this build does not know")
                }
            },
            Err(error) => {
                if spawned.is_none() && !awaiting_election {
                    registration_seen |= config.descriptor_path().exists();
                    if resolved_environment.is_none() {
                        resolved_environment = Some(
                            read_environment_for_launch(config, deadline, baseline, stages).await?,
                        );
                    }
                    report_starting();
                    spawned = Some(spawn_server_or_startup_error(
                        config,
                        baseline,
                        resolved_environment.as_deref().unwrap_or(&[]),
                    )?);
                }
                error
            }
        };
        let spawned_exit = match spawned.as_mut() {
            Some(process) => process
                .try_wait()
                .context("inspect detached server process")?,
            None => None,
        };
        // A server this launched that has exited may have been ended by a
        // Manual stop recorded since the probe, and then that stop, not its
        // exit, is the answer.
        if spawned_exit.is_some() {
            baseline.ensure_not_stopped(config)?;
        }
        if let Some(status) = spawned_exit {
            // Once a registration has been observed, an exiting child may have lost the election
            // during a lock handoff. Wait for the winner instead of spawning into the same race.
            if registration_seen || lifecycle::channel_is_owned(config).unwrap_or(false) {
                spawned = None;
                awaiting_election = registration_seen;
            } else {
                return Err(startup_error(
                    config,
                    StartupFailure::Exited,
                    &format!(
                        "detached Shaman server exited before becoming ready ({})",
                        describe_exit(status)
                    ),
                ));
            }
        }
        // Keep the brief fast cadence local to this startup attempt. A slow server
        // settles at the old probe rate, including across election/replacement races.
        tokio::time::sleep_until((tokio::time::Instant::now() + poll_interval).min(*deadline))
            .await;
        if tokio::time::Instant::now() >= *deadline {
            return Err(startup_error(
                config,
                StartupFailure::TimedOut,
                &format!(
                    "detached Shaman server did not become ready within {:?}: {error:#}",
                    config.startup_timeout
                ),
            ));
        }
        poll_interval = poll_interval
            .saturating_mul(2)
            .min(config.max_readiness_interval);
    }
}

/// Restarts the Channel's Server as a replacement: reads the configured
/// [`crate::ServerEnvironmentSource`] while the old Server still serves, stops
/// the old Server with [`ShutdownReason::Replacement`] (recording no Manual
/// stop, so attached Clients follow and a Keeper starts none of its own), and
/// launches `config`'s Server executable at once, waiting until its successor
/// is ready.
pub(super) async fn restart_server(
    config: &ManagedClientConfig,
    stages: RestartStages<'_>,
) -> Result<crate::protocol::Health> {
    let launching_build_identity = build_identity::for_executable(&config.server_executable)
        .map_err(|error| {
            startup_error(
                config,
                StartupFailure::Unidentified,
                &format!("could not identify the Shaman server executable: {error:#}"),
            )
        })?;
    let baseline = StopBaseline::read(config);

    // Order: read, stop, launch — read the shell's environment while the old
    // Server still serves so the Channel is not left empty while a profile runs.
    let resolved_environment = if let Some(source) = &config.server_environment_source {
        stages(RestartStage::ReadingEnvironment);
        let environment = source.0.read().await;
        baseline.ensure_not_stopped(config)?;
        environment
    } else {
        Vec::new()
    };

    // Announce the transition before stopping the old Server so the calling
    // Client puts up its overlay and notes the replacement before any successor
    // can answer.
    stages(RestartStage::Stopping);
    let deadline = tokio::time::Instant::now() + config.startup_timeout;

    let replaced_instance_id = match lifecycle::inspect_registration(config).await? {
        lifecycle::RegistrationInspection::Live(registration) => {
            let old_id = registration.health.instance_id;
            baseline.ensure_not_stopped(config)?;
            lifecycle::shutdown_registered_instance(
                config,
                &registration,
                ShutdownReason::Replacement,
                deadline,
            )
            .await?;
            Some(old_id)
        }
        lifecycle::RegistrationInspection::Missing
        | lifecycle::RegistrationInspection::Stale(_)
        | lifecycle::RegistrationInspection::Unreachable(_) => None,
    };
    baseline.ensure_not_stopped(config)?;

    // The old Server has now released the Channel; launch its successor at once.
    stages(RestartStage::Launching);
    let mut spawned = Some(spawn_server_or_startup_error(
        config,
        baseline,
        &resolved_environment,
    )?);

    let mut poll_interval = config.initial_readiness_interval;
    loop {
        let probe_deadline =
            (tokio::time::Instant::now() + config.health_check_timeout).min(deadline);
        let probe_result =
            match tokio::time::timeout_at(probe_deadline, lifecycle::probe(config)).await {
                Ok(result) => result,
                Err(_) if tokio::time::Instant::now() >= deadline => {
                    return Err(startup_error(
                        config,
                        StartupFailure::TimedOut,
                        &format!(
                            "restarted Shaman server did not become ready within {:?}",
                            config.startup_timeout
                        ),
                    ));
                }
                Err(_) => Err(anyhow!("authenticated health check timed out")),
            };
        baseline.ensure_not_stopped(config)?;
        let error = match probe_result {
            Ok(registration) => {
                if Some(registration.health.instance_id) == replaced_instance_id {
                    anyhow!("previous Shaman server is still shutting down")
                } else {
                    match registration.health.lifecycle {
                        LifecycleState::Ready
                            if registration.health.protocol_version != PROTOCOL_VERSION =>
                        {
                            let release = AnotherRelease::between(
                                Some(&launching_build_identity),
                                &registration.health.identity,
                            );
                            return Err(StartupError {
                                failure: StartupFailure::WireDiffers,
                                message: release.in_a_terminal().to_owned(),
                                another_release: Some(release),
                            }
                            .into());
                        }
                        LifecycleState::Ready => return Ok(registration.health),
                        LifecycleState::Starting => {
                            anyhow!("restarted Shaman server is still starting")
                        }
                        LifecycleState::Stopping => {
                            anyhow!("restarted Shaman server is stopping")
                        }
                        LifecycleState::Failed => {
                            return Err(startup_error(
                                config,
                                StartupFailure::ReportedFailed,
                                "restarted Shaman server reported failed startup",
                            ));
                        }
                        LifecycleState::Unknown => {
                            anyhow!(
                                "restarted Shaman server stands in a state this build does not know"
                            )
                        }
                    }
                }
            }
            Err(error) => error,
        };
        let spawned_exit = match spawned.as_mut() {
            Some(process) => process
                .try_wait()
                .context("inspect detached server process")?,
            None => None,
        };
        if spawned_exit.is_some() {
            baseline.ensure_not_stopped(config)?;
        }
        if let Some(status) = spawned_exit {
            if lifecycle::channel_is_owned(config).unwrap_or(false) {
                spawned = None;
            } else {
                return Err(startup_error(
                    config,
                    StartupFailure::Exited,
                    &format!(
                        "restarted Shaman server exited before becoming ready ({})",
                        describe_exit(status)
                    ),
                ));
            }
        }
        tokio::time::sleep_until((tokio::time::Instant::now() + poll_interval).min(deadline)).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(startup_error(
                config,
                StartupFailure::TimedOut,
                &format!(
                    "restarted Shaman server did not become ready within {:?}: {error:#}",
                    config.startup_timeout
                ),
            ));
        }
        poll_interval = poll_interval
            .saturating_mul(2)
            .min(config.max_readiness_interval);
    }
}

/// A launch ended by a Manual stop of the channel's server recorded after
/// the launch began: the server it launched stood down, or would have once
/// elected, because a Manual stop is final for every server launched before
/// it (ADR 0002). A managed client takes it as it takes the stop itself.
#[derive(Debug)]
pub struct StoppedDuringLaunch {
    /// The instance whose Manual stop ended the launch.
    pub instance_id: uuid::Uuid,
}

impl std::fmt::Display for StoppedDuringLaunch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Shaman server {} was stopped while this launch was starting one, and a manual stop \
             is final for every server launched before it; start the server again to run one",
            self.instance_id
        )
    }
}

impl std::error::Error for StoppedDuringLaunch {}

/// A detached server this process launched. The server runs on past its
/// client by design, but collecting its exit is still this process's job, as
/// its parent: dropped while the server runs, it hands the server to a thread
/// that waits for it, so a server that exits while its client runs on —
/// stopped, replaced or crashed — is not left a zombie for as long as the
/// client lives. Windows keeps no exited process waiting on its parent.
pub struct LaunchedServer(Option<Child>);

impl LaunchedServer {
    /// How the server exited, once it has; `None` while it runs.
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.0.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    /// The server's process id.
    pub fn id(&self) -> Option<u32> {
        self.0.as_ref().map(Child::id)
    }

    /// Ends the server at once and collects it: one that never became ready, which an update rolls back from.
    pub fn kill(&mut self) -> std::io::Result<()> {
        let Some(child) = self.0.as_mut() else {
            return Ok(());
        };
        if child.try_wait()?.is_none() {
            child.kill()?;
        }
        child.wait().map(|_| ())
    }
}

#[cfg(unix)]
impl Drop for LaunchedServer {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("shaman-server-reaper".to_owned())
            .spawn(move || child.wait());
    }
}

pub(super) fn spawn_detached(
    config: &ManagedClientConfig,
    launched_after: Option<LastStop>,
    resolved_environment: &[(OsString, OsString)],
) -> Result<LaunchedServer> {
    let runtime_dir = config.create_private_runtime_dir()?;

    let log_path = runtime_dir.join(SERVER_LOG_FILE);
    let mut log_options = OpenOptions::new();
    log_options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_options.mode(0o600);
    }
    let stdout = log_options
        .open(&log_path)
        .with_context(|| format!("open server log {log_path:?}"))?;
    protect_current_user_file(&log_path)?;
    let stderr = stdout.try_clone().context("clone server log handle")?;

    tracing::info!(
        executable = %config.server_executable.display(),
        "launching detached Shaman server"
    );
    let mut command = Command::new(&config.server_executable);
    if config.clears_server_environment {
        command.env_clear();
    }
    command
        .arg("__server")
        .arg("--state-dir")
        .arg(config.runtime.state_base_dir())
        .arg("--data-dir")
        .arg(config.runtime.data_base_dir())
        .arg("--channel")
        .arg(config.channel());
    if let Some(config_dir) = config.runtime.config_dir() {
        command.arg("--config-dir").arg(config_dir);
    }
    if let Some(last_stop) = launched_after {
        command.arg("--last-stop").arg(last_stop.to_string());
    }
    if let Some(store) = config.runtime.identity_store() {
        command.arg("--identity-store").arg(store.to_string());
    }
    if let Some(strategy) = config.runtime.identity_strategy() {
        command.arg("--identity-strategy").arg(strategy.to_string());
    }
    if let Some(handoff) = config.election_handoff {
        command
            .arg("--election-handoff-ms")
            .arg(handoff.as_millis().to_string());
    }
    for (key, value) in resolved_environment {
        command.env(key, value);
    }
    for (key, value) in &config.server_environment {
        command.env(key, value);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    launch_detached(&mut command)
        .map(|child| LaunchedServer(Some(child)))
        .context("spawn detached Shaman server")
}

/// Launches `command` the way a managed client launches a server: in a
/// process group of its own, detached from any console, and on Windows
/// without inheriting this process's standard handles, so it holds nothing
/// open of whatever reads this process's output. Every such launch shares
/// one lock, so two at once cannot restore those handles' inheritance while
/// the other is still launching. Exposed for tests that must launch a
/// process the same way; nothing else should need it.
#[doc(hidden)]
pub fn launch_detached(command: &mut Command) -> Result<Child> {
    configure_detached_process(command);
    #[cfg(windows)]
    let _standard_handle_guard = StandardHandleInheritanceGuard::disable()?;
    Ok(command.spawn()?)
}

fn describe_exit(status: ExitStatus) -> String {
    status.code().map_or_else(
        || "terminated by a signal".to_owned(),
        |code| format!("exit code {code}"),
    )
}

/// How far a connect has come, as [`crate::ManagedClient::connect_reporting`] reports it to a
/// client that shows its reader the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectStage {
    /// Looking for the Channel's Server.
    Finding,
    /// Asking the configured [`crate::ServerEnvironmentSource`] for a Server's environment before
    /// launching or replacing one.
    ReadingEnvironment,
    /// None was ready to attach to, or one of another build is being replaced: the configured
    /// executable is being launched and waited on.
    Starting,
    /// A Server is ready, and the streams a client attaches by are being opened.
    Attaching,
}

/// Where a connect reports its stages.
pub(super) type Stages<'a> = &'a (dyn Fn(ConnectStage) + Send + Sync);

/// How far [`crate::restart_server`] has come — in the spec's read, stop, launch
/// order — for a client that keeps its confirmation button busy while the shell
/// is read, puts up its overlay with no grace once the old Server is stopping,
/// and knows whether the old Server has already stopped on any failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartStage {
    /// Asking the configured [`crate::ServerEnvironmentSource`] for a Server's
    /// environment while the old Server still serves.
    ReadingEnvironment,
    /// Stopping the old Server as a replacement.
    Stopping,
    /// The old Server has released the Channel; launching its successor at once.
    Launching,
}

/// Where [`restart_server`] reports its stages.
pub(super) type RestartStages<'a> = &'a (dyn Fn(RestartStage) + Send + Sync);

/// Why a connect found no Server to attach to, for a client that says so in its own words. Every
/// connect that fails for one of these fails with a [`StartupError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupFailure {
    /// The Server's executable could not be read to tell its build: it is missing, say.
    Unidentified,
    /// The Server's executable could not be launched.
    Unlaunchable,
    /// The Server launched exited before it was ready.
    Exited,
    /// No Server was ready within the startup timeout.
    TimedOut,
    /// The Channel's Server reported that its start failed.
    ReportedFailed,
    /// The Channel's Server is of the build the client launches, so it is not replaced, and speaks
    /// a wire other than the client's: the client was built from other source than the Server's
    /// executable, which was replaced since the client started where the two are one `shaman`.
    /// Its [`StartupError`] holds that as [`AnotherRelease::Updated`], and says it as a terminal
    /// does.
    WireDiffers,
    /// The Channel's Server was ready and did not open the streams a client attaches by.
    StreamsDidNotOpen,
}

/// A connect that found no Server to attach to, for a [`StartupFailure`]. It says what happened
/// and, where the Channel's log holds anything, the log's tail, as every connect's failure always
/// has; but for [`StartupFailure::WireDiffers`], which no log or retry helps, and which says only
/// which side to update.
#[derive(Debug)]
pub struct StartupError {
    failure: StartupFailure,
    message: String,
    another_release: Option<AnotherRelease>,
}

impl StartupError {
    pub fn failure(&self) -> StartupFailure {
        self.failure
    }

    /// Which side to update, where the connect met a Server of another release: always so for
    /// [`StartupFailure::WireDiffers`], and never for any other failure.
    pub fn another_release(&self) -> Option<AnotherRelease> {
        self.another_release
    }

    /// A connect's failure for `failure`, saying `message`, as a test of a client stands one in.
    #[cfg(any(test, feature = "test-support"))]
    pub fn standing_in(failure: StartupFailure, message: impl Into<String>) -> Self {
        Self {
            failure,
            message: message.into(),
            another_release: (failure == StartupFailure::WireDiffers)
                .then_some(AnotherRelease::Updated),
        }
    }
}

impl std::fmt::Display for StartupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for StartupError {}

pub(super) fn startup_error(
    config: &ManagedClientConfig,
    failure: StartupFailure,
    message: &str,
) -> anyhow::Error {
    tracing::error!("{message}");
    let log_path = log_path(config);
    let message = match read_log_tail(&log_path) {
        Ok(tail) if !tail.is_empty() => format!(
            "{message}. Inspect {log_path:?} and retry.\nRecent server log ({log_path:?}):\n{tail}"
        ),
        _ => format!("{message}. Inspect {log_path:?} and retry."),
    };
    StartupError {
        failure,
        message,
        another_release: None,
    }
    .into()
}

pub(super) fn log_path(config: &ManagedClientConfig) -> PathBuf {
    config.state_dir().join(SERVER_LOG_FILE)
}

/// The last [`SERVER_LOG_TAIL_BYTES`] of the log at `path`, trimmed.
pub(super) fn read_log_tail(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("open server log {path:?}"))?;
    let length = file.metadata().context("read server log metadata")?.len();
    file.seek(SeekFrom::Start(
        length.saturating_sub(SERVER_LOG_TAIL_BYTES),
    ))
    .context("seek to recent server log")?;
    let mut tail = Vec::with_capacity(SERVER_LOG_TAIL_BYTES as usize);
    file.read_to_end(&mut tail)
        .context("read recent server log")?;
    Ok(String::from_utf8_lossy(&tail).trim().to_owned())
}

#[cfg(unix)]
fn configure_detached_process(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn configure_detached_process(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
}

#[cfg(windows)]
static STANDARD_HANDLE_INHERITANCE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(windows)]
struct StandardHandleInheritanceGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    changed: Vec<(windows_sys::Win32::Foundation::HANDLE, u32)>,
}

#[cfg(windows)]
impl StandardHandleInheritanceGuard {
    fn disable() -> Result<Self> {
        use windows_sys::Win32::{
            Foundation::{
                GetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
                SetHandleInformation,
            },
            System::Console::{
                GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            },
        };

        let lock = STANDARD_HANDLE_INHERITANCE
            .lock()
            .map_err(|_| anyhow!("standard handle inheritance lock is poisoned"))?;
        let mut guard = Self {
            _lock: lock,
            changed: Vec::new(),
        };
        for standard_handle in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: GetStdHandle returns a borrowed process-wide handle.
            let handle = unsafe { GetStdHandle(standard_handle) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut flags = 0;
            // SAFETY: flags points to writable storage and handle is borrowed for this call.
            if unsafe { GetHandleInformation(handle, &mut flags) } == 0 {
                return Err(std::io::Error::last_os_error())
                    .context("inspect standard handle inheritance");
            }
            if flags & HANDLE_FLAG_INHERIT == 0 {
                continue;
            }
            // SAFETY: this changes only the inheritance flag on a valid process handle.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(std::io::Error::last_os_error())
                    .context("disable standard handle inheritance");
            }
            guard.changed.push((handle, flags));
        }
        Ok(guard)
    }
}

#[cfg(windows)]
impl Drop for StandardHandleInheritanceGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

        for (handle, flags) in self.changed.drain(..) {
            // SAFETY: each borrowed handle is process-wide and remains valid across spawn.
            unsafe {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, flags & HANDLE_FLAG_INHERIT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use axum::{Json, Router, extract::State, routing};

    use super::*;
    use crate::{
        ServerEnvironmentFuture, ServerEnvironmentSource,
        protocol::{Health, RuntimeDescriptor, ServerIdentity},
    };

    struct DelayedSource {
        delay: Duration,
        calls: Arc<AtomicUsize>,
        on_read: Option<Arc<dyn Fn() + Send + Sync>>,
        entries: Vec<(OsString, OsString)>,
    }

    impl ServerEnvironmentSource for DelayedSource {
        fn read(&self) -> ServerEnvironmentFuture {
            let delay = self.delay;
            let calls = Arc::clone(&self.calls);
            let on_read = self.on_read.clone();
            let entries = self.entries.clone();
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if let Some(on_read) = on_read {
                    on_read();
                }
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                entries
            })
        }
    }

    #[tokio::test]
    async fn without_a_source_reading_environment_emits_no_stage_and_leaves_deadline_alone() {
        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "issue-888-no-source")
            .unwrap()
            .with_startup_timeout(Duration::from_millis(50));
        assert!(config.server_environment_source.is_none());
        let baseline = StopBaseline::read(&config);
        let original = tokio::time::Instant::now() + Duration::from_millis(20);
        let mut deadline = original;
        let stages = Mutex::new(Vec::new());
        let env = read_environment_for_launch(&config, &mut deadline, baseline, &|stage| {
            stages.lock().unwrap().push(stage);
        })
        .await
        .unwrap();
        assert!(env.is_empty());
        assert!(stages.lock().unwrap().is_empty());
        assert_eq!(deadline, original);
    }

    #[tokio::test]
    async fn reading_environment_resets_the_startup_deadline_from_after_the_read() {
        let state = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(DelayedSource {
            delay: Duration::from_millis(60),
            calls: Arc::clone(&calls),
            on_read: None,
            entries: vec![(OsString::from("FROM_SHELL"), OsString::from("yes"))],
        });
        let timeout = Duration::from_millis(40);
        let config = ManagedClientConfig::new(state.path(), "issue-888-deadline")
            .unwrap()
            .with_startup_timeout(timeout)
            .with_server_environment_source(source);
        assert!(config.server_environment_source.is_some());
        let baseline = StopBaseline::read(&config);
        let before = tokio::time::Instant::now();
        let mut deadline = before + timeout;
        let stages = Mutex::new(Vec::new());
        let env = read_environment_for_launch(&config, &mut deadline, baseline, &|stage| {
            stages.lock().unwrap().push(stage);
        })
        .await
        .unwrap();
        let after = tokio::time::Instant::now();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(*stages.lock().unwrap(), [ConnectStage::ReadingEnvironment]);
        assert_eq!(env, [(OsString::from("FROM_SHELL"), OsString::from("yes"))]);
        // The 60ms read outlasted the initial 40ms deadline, yet the reset deadline
        // gives the full 40ms budget counting from after the read completed.
        assert!(
            deadline >= after + Duration::from_millis(25),
            "deadline was not reset after the read: before={before:?}, after={after:?}, deadline={deadline:?}"
        );
    }

    #[tokio::test]
    async fn a_manual_stop_recorded_during_the_environment_read_ends_the_launch() {
        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "issue-888-stopped-mid-read").unwrap();
        config.create_private_runtime_dir().unwrap();
        let stop_path = config.runtime.last_stop_path();
        let stopped_id = uuid::Uuid::new_v4();
        let calls = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(DelayedSource {
            delay: Duration::ZERO,
            calls: Arc::clone(&calls),
            on_read: Some(Arc::new(move || {
                crate::channel::record_stop(&stop_path, stopped_id).unwrap();
            })),
            entries: Vec::new(),
        });
        let config = config.with_server_environment_source(source);
        let baseline = StopBaseline::read(&config);
        let mut deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let error = read_environment_for_launch(&config, &mut deadline, baseline, &|_| {})
            .await
            .expect_err("manual stop during read must end the launch");
        let stopped = error
            .downcast_ref::<StoppedDuringLaunch>()
            .expect("StoppedDuringLaunch");
        assert_eq!(stopped.instance_id, stopped_id);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn replacing_a_server_of_another_build_reads_the_environment_before_stopping_it() {
        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "issue-888-replace-order")
            .unwrap()
            .with_startup_timeout(Duration::from_millis(250));
        config.create_private_runtime_dir().unwrap();

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let old_instance = uuid::Uuid::new_v4();
        let old_identity = ServerIdentity {
            instance_id: old_instance,
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:older-test-build".to_owned(),
        };
        let health = Health::new(old_identity.clone(), LifecycleState::Ready);

        #[derive(Clone)]
        struct MockState {
            health: Health,
            order: Arc<Mutex<Vec<&'static str>>>,
            stopped: Arc<AtomicUsize>,
            descriptor_path: PathBuf,
        }

        let stopped = Arc::new(AtomicUsize::new(0));
        let app_state = MockState {
            health,
            order: Arc::clone(&order),
            stopped: Arc::clone(&stopped),
            descriptor_path: config.descriptor_path(),
        };
        let app = Router::new()
            .route(
                "/health",
                routing::get(|State(state): State<MockState>| async move {
                    if state.stopped.load(Ordering::SeqCst) > 0 {
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({})),
                        );
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(serde_json::to_value(&state.health).unwrap()),
                    )
                }),
            )
            .route(
                "/v1/server/stop",
                routing::post(|State(state): State<MockState>| async move {
                    state.order.lock().unwrap().push("stop");
                    state.stopped.fetch_add(1, Ordering::SeqCst);
                    let _ = std::fs::remove_file(&state.descriptor_path);
                    axum::http::StatusCode::OK
                }),
            )
            .with_state(app_state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let descriptor = RuntimeDescriptor::new(
            format!("http://{addr}"),
            "test-token".to_owned(),
            old_identity,
        );
        crate::channel::publish_runtime_file(
            &config.descriptor_path(),
            "runtime descriptor",
            &serde_json::to_vec(&descriptor).unwrap(),
        )
        .unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let order_for_read = Arc::clone(&order);
        let source = Arc::new(DelayedSource {
            delay: Duration::from_millis(10),
            calls: Arc::clone(&calls),
            on_read: Some(Arc::new(move || {
                order_for_read.lock().unwrap().push("read");
            })),
            entries: Vec::new(),
        });
        // Point server_executable at a non-executable file whose build identity differs so
        // spawning fails immediately after the replacement stop without launching a real server.
        let fake_exe = state.path().join("fake-shaman");
        std::fs::write(&fake_exe, b"not-a-real-binary").unwrap();
        let config = config
            .with_server_executable(&fake_exe)
            .with_server_environment_source(source);
        let baseline = StopBaseline::read(&config);
        let mut deadline = tokio::time::Instant::now() + config.startup_timeout;
        let stages = Mutex::new(Vec::new());
        let error = ensure_server(&config, &mut deadline, baseline, &|stage| {
            stages.lock().unwrap().push(stage);
        })
        .await
        .err()
        .expect("non-executable fake binary fails at launch");
        server_task.abort();

        assert_eq!(
            *order.lock().unwrap(),
            ["read", "stop"],
            "environment must be read while the old Server still serves, then stopped"
        );
        assert_eq!(
            error
                .downcast_ref::<StartupError>()
                .map(StartupError::failure),
            Some(StartupFailure::Unlaunchable),
            "launch must be attempted immediately after the replacement stop"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "environment is read once for the replacement, not a second time before launch"
        );
        assert_eq!(
            *stages.lock().unwrap(),
            [ConnectStage::ReadingEnvironment, ConnectStage::Starting]
        );
    }

    #[tokio::test]
    async fn restart_server_reads_environment_while_old_server_serves_then_stops_as_replacement_and_launches()
     {
        use crate::protocol::ServerShutdown;

        let state = tempfile::tempdir().unwrap();
        let config = ManagedClientConfig::new(state.path(), "issue-889-restart-order")
            .unwrap()
            .with_startup_timeout(Duration::from_millis(250));
        config.create_private_runtime_dir().unwrap();

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let stop_reasons = Arc::new(Mutex::new(Vec::<ShutdownReason>::new()));
        let old_instance = uuid::Uuid::new_v4();
        let old_identity = ServerIdentity {
            instance_id: old_instance,
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:same-build".to_owned(),
        };
        let health = Health::new(old_identity.clone(), LifecycleState::Ready);

        #[derive(Clone)]
        struct MockState {
            health: Health,
            order: Arc<Mutex<Vec<&'static str>>>,
            stop_reasons: Arc<Mutex<Vec<ShutdownReason>>>,
            stopped: Arc<AtomicUsize>,
            descriptor_path: PathBuf,
        }

        let stopped = Arc::new(AtomicUsize::new(0));
        let app_state = MockState {
            health,
            order: Arc::clone(&order),
            stop_reasons: Arc::clone(&stop_reasons),
            stopped: Arc::clone(&stopped),
            descriptor_path: config.descriptor_path(),
        };
        let app = Router::new()
            .route(
                "/health",
                routing::get(|State(state): State<MockState>| async move {
                    if state.stopped.load(Ordering::SeqCst) > 0 {
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({})),
                        );
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(serde_json::to_value(&state.health).unwrap()),
                    )
                }),
            )
            .route(
                "/v1/server/stop",
                routing::post(
                    |State(state): State<MockState>, Json(body): Json<ServerShutdown>| async move {
                        state.order.lock().unwrap().push("stop");
                        state.stop_reasons.lock().unwrap().push(body.reason);
                        state.stopped.fetch_add(1, Ordering::SeqCst);
                        let _ = std::fs::remove_file(&state.descriptor_path);
                        axum::http::StatusCode::OK
                    },
                ),
            )
            .with_state(app_state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let descriptor = RuntimeDescriptor::new(
            format!("http://{addr}"),
            "test-token".to_owned(),
            old_identity,
        );
        crate::channel::publish_runtime_file(
            &config.descriptor_path(),
            "runtime descriptor",
            &serde_json::to_vec(&descriptor).unwrap(),
        )
        .unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let order_for_read = Arc::clone(&order);
        let stopped_during_read = Arc::clone(&stopped);
        let saw_serving_during_read = Arc::new(AtomicUsize::new(0));
        let saw_serving_clone = Arc::clone(&saw_serving_during_read);
        let source = Arc::new(DelayedSource {
            delay: Duration::from_millis(10),
            calls: Arc::clone(&calls),
            on_read: Some(Arc::new(move || {
                order_for_read.lock().unwrap().push("read");
                if stopped_during_read.load(Ordering::SeqCst) == 0 {
                    saw_serving_clone.fetch_add(1, Ordering::SeqCst);
                }
            })),
            entries: vec![(OsString::from("FROM_SHELL"), OsString::from("fresh"))],
        });
        let fake_exe = state.path().join("fake-shaman");
        std::fs::write(&fake_exe, b"not-a-real-binary").unwrap();
        let config = config
            .with_server_executable(&fake_exe)
            .with_server_environment_source(source);

        let stages = Mutex::new(Vec::new());
        let error = restart_server(&config, &|stage| {
            stages.lock().unwrap().push(stage);
        })
        .await
        .expect_err("non-executable fake binary fails at launch after stop");
        server_task.abort();

        assert_eq!(saw_serving_during_read.load(Ordering::SeqCst), 1);
        assert_eq!(*order.lock().unwrap(), ["read", "stop"]);
        assert_eq!(
            *stop_reasons.lock().unwrap(),
            [ShutdownReason::Replacement],
            "restart must stop the old Server as a Replacement, never Manual"
        );
        assert_eq!(
            error
                .downcast_ref::<StartupError>()
                .map(StartupError::failure),
            Some(StartupFailure::Unlaunchable),
            "launch must be attempted immediately after stop"
        );
        assert_eq!(
            *stages.lock().unwrap(),
            [
                RestartStage::ReadingEnvironment,
                RestartStage::Stopping,
                RestartStage::Launching,
            ]
        );
        assert_eq!(
            config.runtime.last_stop().unwrap().stopped_instance(),
            None,
            "a replacement must record no Manual stop"
        );
    }

    #[tokio::test]
    async fn restart_server_without_env_source_emits_restarting_without_reading_environment() {
        let state = tempfile::tempdir().unwrap();
        let fake_exe = state.path().join("fake-shaman");
        std::fs::write(&fake_exe, b"not-a-real-binary").unwrap();
        let config = ManagedClientConfig::new(state.path(), "issue-889-no-env")
            .unwrap()
            .with_server_executable(&fake_exe)
            .with_startup_timeout(Duration::from_millis(200));

        let stages = Mutex::new(Vec::new());
        let error = restart_server(&config, &|stage| {
            stages.lock().unwrap().push(stage);
        })
        .await
        .expect_err("fake binary cannot be launched");

        assert_eq!(
            *stages.lock().unwrap(),
            [RestartStage::Stopping, RestartStage::Launching]
        );
        assert_eq!(
            error
                .downcast_ref::<StartupError>()
                .map(StartupError::failure),
            Some(StartupFailure::Unlaunchable)
        );
    }

    #[tokio::test]
    async fn restart_server_honours_manual_stop_recorded_during_environment_read() {
        let state = tempfile::tempdir().unwrap();
        let fake_exe = state.path().join("fake-shaman");
        std::fs::write(&fake_exe, b"not-a-real-binary").unwrap();
        let config = ManagedClientConfig::new(state.path(), "issue-889-stopped-mid-read")
            .unwrap()
            .with_server_executable(&fake_exe);
        config.create_private_runtime_dir().unwrap();
        let stop_path = config.runtime.last_stop_path();
        let stopped_id = uuid::Uuid::new_v4();
        let calls = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(DelayedSource {
            delay: Duration::ZERO,
            calls: Arc::clone(&calls),
            on_read: Some(Arc::new(move || {
                crate::channel::record_stop(&stop_path, stopped_id).unwrap();
            })),
            entries: Vec::new(),
        });
        let config = config.with_server_environment_source(source);

        let stages = Mutex::new(Vec::new());
        let error = restart_server(&config, &|stage| {
            stages.lock().unwrap().push(stage);
        })
        .await
        .expect_err("manual stop during read must end the restart");

        let stopped = error
            .downcast_ref::<StoppedDuringLaunch>()
            .expect("StoppedDuringLaunch");
        assert_eq!(stopped.instance_id, stopped_id);
        assert_eq!(*stages.lock().unwrap(), [RestartStage::ReadingEnvironment]);
    }

    #[tokio::test]
    async fn replace_instance_id_replaces_a_matching_same_build_server() {
        let state = tempfile::tempdir().unwrap();
        let fake_exe = state.path().join("fake-shaman");
        std::fs::write(&fake_exe, b"not-a-real-binary").unwrap();
        let same_build = build_identity::for_executable(&fake_exe).unwrap();

        let target_instance = uuid::Uuid::new_v4();
        let identity = ServerIdentity {
            instance_id: target_instance,
            pid: std::process::id(),
            protocol_version: PROTOCOL_VERSION,
            build_identity: same_build,
        };
        let health = Health::new(identity.clone(), LifecycleState::Ready);

        #[derive(Clone)]
        struct MockState {
            health: Health,
            stopped: Arc<AtomicUsize>,
            descriptor_path: PathBuf,
        }

        let base_config = ManagedClientConfig::new(state.path(), "replace-instance-id")
            .unwrap()
            .with_startup_timeout(Duration::from_millis(250))
            .with_server_executable(&fake_exe);
        base_config.create_private_runtime_dir().unwrap();

        let stopped = Arc::new(AtomicUsize::new(0));
        let app_state = MockState {
            health,
            stopped: Arc::clone(&stopped),
            descriptor_path: base_config.descriptor_path(),
        };
        let app = Router::new()
            .route(
                "/health",
                routing::get(|State(state): State<MockState>| async move {
                    if state.stopped.load(Ordering::SeqCst) > 0 {
                        return (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({})),
                        );
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(serde_json::to_value(&state.health).unwrap()),
                    )
                }),
            )
            .route(
                "/v1/server/stop",
                routing::post(|State(state): State<MockState>| async move {
                    state.stopped.fetch_add(1, Ordering::SeqCst);
                    let _ = std::fs::remove_file(&state.descriptor_path);
                    axum::http::StatusCode::OK
                }),
            )
            .with_state(app_state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let descriptor =
            RuntimeDescriptor::new(format!("http://{addr}"), "test-token".to_owned(), identity);
        crate::channel::publish_runtime_file(
            &base_config.descriptor_path(),
            "runtime descriptor",
            &serde_json::to_vec(&descriptor).unwrap(),
        )
        .unwrap();

        // A different instance ID attaches without replacing the same-build server.
        let non_matching = base_config
            .clone()
            .with_replace_instance_id(uuid::Uuid::new_v4());
        let baseline = StopBaseline::read(&non_matching);
        let mut deadline = tokio::time::Instant::now() + non_matching.startup_timeout;
        let attached = ensure_server(&non_matching, &mut deadline, baseline, &|_| {})
            .await
            .expect("non-matching replace_instance_id attaches to same-build server");
        assert_eq!(attached.health.instance_id, target_instance);
        assert_eq!(stopped.load(Ordering::SeqCst), 0);

        // Matching replace_instance_id stops the same-build server as a replacement and launches.
        let matching = base_config.with_replace_instance_id(target_instance);
        let baseline = StopBaseline::read(&matching);
        let mut deadline = tokio::time::Instant::now() + matching.startup_timeout;
        let error = ensure_server(&matching, &mut deadline, baseline, &|_| {})
            .await
            .err()
            .expect("non-executable fake binary fails at replacement launch");
        server_task.abort();

        assert_eq!(
            stopped.load(Ordering::SeqCst),
            1,
            "matching replace_instance_id must stop the same-build server for replacement"
        );
        assert_eq!(
            error
                .downcast_ref::<StartupError>()
                .map(StartupError::failure),
            Some(StartupFailure::Unlaunchable)
        );
    }
}
