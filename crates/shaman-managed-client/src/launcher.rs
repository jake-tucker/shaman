//! Detached process launching and authenticated readiness.

use std::{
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

pub(super) async fn ensure_server(
    config: &ManagedClientConfig,
    deadline: tokio::time::Instant,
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
    let mut spawned = None;
    let mut registration_seen = false;
    let mut awaiting_election = false;
    let mut poll_interval = config.initial_readiness_interval;
    if tokio::time::Instant::now() >= deadline {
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
            (tokio::time::Instant::now() + config.health_check_timeout).min(deadline);
        let probe_result =
            match tokio::time::timeout_at(probe_deadline, lifecycle::probe(config)).await {
                Ok(result) => result,
                Err(_) if tokio::time::Instant::now() >= deadline => {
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
                    if registration.health.build_identity != launching_build_identity =>
                {
                    spawned = None;
                    registration_seen = true;
                    report_starting();
                    lifecycle::shutdown_registered_instance(
                        config,
                        &registration,
                        ShutdownReason::Replacement,
                        deadline,
                    )
                    .await?;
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
                    report_starting();
                    spawned = Some(spawn_detached(config, baseline.0).map_err(|spawn_error| {
                        startup_error(
                            config,
                            StartupFailure::Unlaunchable,
                            &format!(
                                "could not launch the detached Shaman server: {spawn_error:#}"
                            ),
                        )
                    })?);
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
        tokio::time::sleep_until((tokio::time::Instant::now() + poll_interval).min(deadline)).await;
        if tokio::time::Instant::now() >= deadline {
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
pub(super) struct LaunchedServer(Option<Child>);

impl LaunchedServer {
    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.0.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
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
    if let Some(handoff) = config.election_handoff {
        command
            .arg("--election-handoff-ms")
            .arg(handoff.as_millis().to_string());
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
    /// None was ready to attach to, or one of another build is being replaced: the configured
    /// executable is being launched and waited on.
    Starting,
    /// A Server is ready, and the streams a client attaches by are being opened.
    Attaching,
}

/// Where a connect reports its stages.
pub(super) type Stages<'a> = &'a (dyn Fn(ConnectStage) + Send + Sync);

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
