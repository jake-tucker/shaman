//! The Server's start: finding the Channel's Server, starting the `shaman` the app carries where none is ready, and
//! attaching to it.
//!
//! The start belongs to the process, not to a window, since the process holds only what there is one of however many
//! windows are open, and nothing a window shows: one [`ServerStart`] runs a tokio runtime on a thread of its own, and
//! a window asks it for a start through the [`StartRequests`] it holds. Each [`StartEvent`] crosses back to the window
//! through the one function that lands it there, which the executable calls from `AppHandle::update` and a test calls
//! directly. The start itself retries nothing: one that fails stays failed until it is asked for again. Once its
//! client has attached it hands it to the run ([`crate::run`]), on the same thread, which reads everything the Server
//! says from the first answer on and decides when the start is over: once the Server's Settings have arrived, within the
//! attach limit, a Server lost before then followed through the client's own recovery, which may launch the carried
//! `shaman` again on its backoff for a Server that crashed, within that limit, but neither replaces a Server of another
//! release nor passes a Manual stop. A Manual stop and a Server of another release are not failures: whenever either
//! lands, starting or attached, the start says so and lets go of its client, which then neither starts the Server again
//! nor replaces it.
//!
//! Public, and hidden from the docs, for the Server-backed tests alone, whose test executable is also the `shaman`
//! the app starts. It names no Rune type.

use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use shaman_client_runtime::RuntimeTimings;
use shaman_managed_client::{
    AnotherRelease, ConnectStage, ManagedClient, ManagedClientConfig, RestartStage, StartupError,
    StartupFailure, StoppedDuringLaunch,
};
use tokio::sync::mpsc;

use crate::run::{Handed, Replier};
use crate::shell_env::ShellEnvOutcome;

/// How long a start waits, once a Server has been attached to, for its Settings: as long as the connect waits for a
/// Server to be ready.
const ATTACH_LIMIT: Duration = Duration::from_secs(15);

/// What a start reaches the Channel's Server with.
#[derive(Clone, Debug)]
pub struct StartConfig {
    pub(crate) client: ManagedClientConfig,
    carried: PathBuf,
    pub(crate) attach_limit: Duration,
    pub(crate) runtime: RuntimeTimings,
    /// How often the run reads an update's apply journal while an apply is watched.
    pub(crate) journal_poll: Duration,
    /// Who every run of this process claims a rollback's Notice as, so a claim whose answer one run's end lost is
    /// known for the same app when the next run asks it again.
    pub(crate) notice_claimant: uuid::Uuid,
    #[cfg(unix)]
    shell_env: Option<crate::shell_env::ShellEnvConfig>,
}

impl StartConfig {
    /// A start that reaches the Channel's Server as `client` does, and starts the `shaman` at `carried` where none is
    /// ready. The timings a start waits on are `client`'s: [`ManagedClientConfig::with_startup_timeout`] is the start
    /// limit.
    pub fn new(client: ManagedClientConfig, carried: impl Into<PathBuf>) -> StartConfig {
        let carried = carried.into();
        StartConfig {
            client: client.with_server_executable(&carried),
            carried,
            attach_limit: ATTACH_LIMIT,
            runtime: RuntimeTimings::default(),
            journal_poll: shaman_client_model::update::APPLY_JOURNAL_POLL,
            notice_claimant: uuid::Uuid::new_v4(),
            #[cfg(unix)]
            shell_env: None,
        }
    }

    /// Reads the user's shell environment with `shell_env` before each Server launch or replacement
    /// (macOS and Linux only).
    #[cfg(unix)]
    pub fn with_shell_env(mut self, shell_env: crate::shell_env::ShellEnvConfig) -> StartConfig {
        self.shell_env = Some(shell_env);
        self
    }

    /// Bounds how long a start waits, once its connect has returned, for the Server's Settings, past which it fails;
    /// injectable so a test meets it in milliseconds.
    pub fn with_attach_limit(mut self, limit: Duration) -> StartConfig {
        self.attach_limit = limit;
        self
    }

    /// Reads an update's apply journal every `poll` while an apply is watched, which a test sets to milliseconds.
    pub fn with_journal_poll(mut self, poll: Duration) -> StartConfig {
        self.journal_poll = poll;
        self
    }

    /// Times the run's own timers by `timings`, which a test sets to milliseconds.
    pub fn with_runtime_timings(mut self, timings: RuntimeTimings) -> StartConfig {
        self.runtime = timings;
        self
    }
}

/// What a start says to the window as it goes.
pub enum StartEvent {
    /// How far the connect has come.
    Stage(ConnectStage),
    /// The start failed, and nothing retries it by itself.
    Failed(StartFailure),
    /// The Channel's Server was stopped by its user, a Manual stop, while the start was under way, while its client
    /// recovered it, or once attached. Nothing starts it again until a window asks.
    Stopped,
    /// The Channel's Server is of another release and speaks a wire the app does not, which the app never replaces:
    /// found as the start launched, or after a `shaman` of that release replaced the one attached to.
    AnotherRelease(AnotherRelease),
    /// The start handed its client over to the run, as the client attached: the one route every reply the window's
    /// model makes takes back to it, to every event the run hands the window and for every act of its reader. What the
    /// Server says from its first answer on follows, as [`StartEvent::Handed`].
    Running(Replier),
    /// Where this Channel's `server.log` lives, for surfaces that offer "Show log" while attached (such as the
    /// reconnect overlay once an attempt has failed outright, or a startup diagnostics Notice).
    ServerLog(PathBuf),
    /// Outcome of reading the user's shell environment before launching or replacing a Server.
    ShellEnvironment(ShellEnvOutcome),
    /// How far a requested Restart has come: reading the shell's environment (dialog button busy), stopping the old
    /// Server ("Restarting Shaman…" overlay standing with no grace), or launching its successor.
    RestartStage(RestartStage),
    /// A requested Restart did not finish before a successor became ready; `stopped_old_server` says whether the old
    /// Server had already released the Channel when the failure occurred.
    RestartFailed {
        failure: StartFailure,
        stopped_old_server: bool,
    },
    /// An event the run hands the window, to be taken and answered through the route [`StartEvent::Running`] brought.
    Handed(Box<Handed>),
}

impl std::fmt::Debug for StartEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartEvent::Stage(stage) => formatter.debug_tuple("Stage").field(stage).finish(),
            StartEvent::Failed(failure) => formatter.debug_tuple("Failed").field(failure).finish(),
            StartEvent::Stopped => formatter.write_str("Stopped"),
            StartEvent::AnotherRelease(release) => formatter
                .debug_tuple("AnotherRelease")
                .field(release)
                .finish(),
            StartEvent::Running(_) => formatter.write_str("Running"),
            StartEvent::ServerLog(log) => formatter.debug_tuple("ServerLog").field(log).finish(),
            StartEvent::ShellEnvironment(outcome) => formatter
                .debug_tuple("ShellEnvironment")
                .field(outcome)
                .finish(),
            StartEvent::RestartStage(stage) => {
                formatter.debug_tuple("RestartStage").field(stage).finish()
            }
            StartEvent::RestartFailed {
                failure,
                stopped_old_server,
            } => formatter
                .debug_struct("RestartFailed")
                .field("failure", failure)
                .field("stopped_old_server", stopped_old_server)
                .finish(),
            StartEvent::Handed(handed) => formatter
                .debug_tuple("Handed")
                .field(&handed.event)
                .finish(),
        }
    }
}

/// A start that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartFailure {
    pub cause: Cause,
    /// What the start said of it, where its cause is one the window has no sentence of its own for: shown in the
    /// failure's disclosure and copied with it. A cause the window says in its own words keeps nothing more, since
    /// the launcher's words for it are a terminal's or an engineer's.
    pub error: Option<String>,
    /// The Channel's `server.log`, where there is one to show.
    pub log: Option<PathBuf>,
    /// The last of that log, where it holds anything.
    pub log_tail: Option<String>,
}

/// Why a start failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// There is no `shaman` where the app carries it.
    Missing { carried: PathBuf },
    /// The app could not tell what to start its Server from: its own executable, or this user's directories.
    Unconfigured,
    /// The connect found no Server to attach to, for a reason it names.
    Startup(StartupFailure),
    /// The Server attached to was lost, or said nothing for the attach limit, before its Settings arrived.
    Lost,
    /// The run ended once attached, its client having stopped, which [`StartFailure::error`] says.
    Ended,
    /// The run ended once attached as the open Session's own stream failed in a way no recovery mends: it sent what
    /// this app cannot read, which [`StartFailure::error`] says. Trying again leaves that Session.
    SessionUnreadable,
    /// The Channel's Server is of another release, as the connect told it, where the window says so as a failure: in a
    /// development build, whose `shaman` was built apart from it.
    AnotherRelease(AnotherRelease),
    /// A failure the start has no name for, which [`StartFailure::error`] says.
    Unexplained,
}

impl StartFailure {
    /// A start that failed for `cause` on the Channel `client` reaches, the start having said `error` of it.
    pub(crate) fn new(
        cause: Cause,
        error: Option<String>,
        client: Option<&ManagedClientConfig>,
    ) -> StartFailure {
        let log = client
            .map(ManagedClientConfig::server_log_path)
            .filter(|log| log.is_file());
        StartFailure {
            cause,
            error,
            log_tail: log
                .as_ref()
                .and(client)
                .and_then(ManagedClientConfig::server_log_tail),
            log,
        }
    }

    /// A start that met a Server of another release, `release`, as the connect told it, which no log or retry helps.
    pub(crate) fn of_another_release(release: AnotherRelease) -> StartFailure {
        StartFailure::new(Cause::AnotherRelease(release), None, None)
    }

    /// A start that could not tell what to start from, for `error`.
    pub(crate) fn unconfigured(error: &anyhow::Error) -> StartFailure {
        StartFailure::new(Cause::Unconfigured, Some(format!("{error:#}")), None)
    }

    /// A connect's failure, by what it names of it.
    pub(crate) fn of_connect(error: &anyhow::Error, client: &ManagedClientConfig) -> StartFailure {
        if let Some(startup) = error.downcast_ref::<StartupError>() {
            return StartFailure::new(Cause::Startup(startup.failure()), None, Some(client));
        }
        StartFailure::new(Cause::Unexplained, Some(format!("{error:#}")), Some(client))
    }
}

/// What a connect that found no Server to attach to comes to: a Manual stop recorded while it was under way, a
/// Server of another release, which the launcher meets where its `shaman` on disk is the Server's own build and the
/// app speaks another wire, or a failure.
pub(crate) fn of_connect(error: &anyhow::Error, client: &ManagedClientConfig) -> StartEvent {
    if error.downcast_ref::<StoppedDuringLaunch>().is_some() {
        return StartEvent::Stopped;
    }
    if let Some(release) = error
        .downcast_ref::<StartupError>()
        .and_then(StartupError::another_release)
    {
        return StartEvent::AnotherRelease(release);
    }
    StartEvent::Failed(StartFailure::of_connect(error, client))
}

/// What a window asks of the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartRequest {
    /// Start afresh, as "Try again" and "Start server" ask. One already attached is not started again.
    Start,
    /// Restart this machine's Server as a replacement: read the shell's environment while the old Server still serves,
    /// stop it as a replacement, and launch the carried `shaman` at once.
    Restart,
}

/// Where a window asks the process's start for a start: the sender Rune's state keeps.
#[derive(Clone, Debug)]
pub struct StartRequests(mpsc::UnboundedSender<StartRequest>);

/// What the start hears a window's requests on.
#[derive(Debug)]
pub struct ReceivedRequests(mpsc::UnboundedReceiver<StartRequest>);

impl StartRequests {
    /// A window's requests and where they are heard. A test keeps the receiving end to see what was asked.
    pub fn channel() -> (StartRequests, ReceivedRequests) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (StartRequests(sender), ReceivedRequests(receiver))
    }

    pub fn ask(&self, request: StartRequest) {
        // A start that has gone, as in a headless run that starts none, hears nothing, and there is nothing to do.
        let _ = self.0.send(request);
    }
}

impl ReceivedRequests {
    /// The next request not yet taken, if one was asked for.
    pub fn try_next(&mut self) -> Option<StartRequest> {
        self.0.try_recv().ok()
    }
}

/// Where a start's events go: the window, by way of `AppHandle::update`, or a test.
pub type Land = Arc<dyn Fn(StartEvent) + Send + Sync>;

/// The process's start, on a thread of its own. It begins a start at once, and another each time a window asks for
/// one while none is attached. Dropped, it leaves the thread to end with the process, and the Server runs on.
pub struct ServerStart {
    _thread: std::thread::JoinHandle<()>,
}

impl ServerStart {
    /// Starts on `config`, or says why it cannot where there is no config to start on, landing every event with
    /// `land`.
    pub fn spawn(
        config: Result<StartConfig, anyhow::Error>,
        requests: ReceivedRequests,
        land: Land,
    ) -> std::io::Result<ServerStart> {
        let thread = std::thread::Builder::new()
            .name("shaman-server-start".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let error = format!("could not build the start's runtime: {error}");
                        land(StartEvent::Failed(StartFailure::new(
                            Cause::Unexplained,
                            Some(error),
                            None,
                        )));
                        return;
                    }
                };
                runtime.block_on(serve(config, requests, land));
            })?;
        Ok(ServerStart { _thread: thread })
    }
}

/// Starts at once, and again at each `Start` request while none is attached, and carries out each `Restart` request
/// while attached, until the window's requests end.
async fn serve(
    config: Result<StartConfig, anyhow::Error>,
    mut requests: ReceivedRequests,
    land: Land,
) {
    let mut attached = start_once(&config, &land).await;
    while let Some(request) = requests.0.recv().await {
        match request {
            StartRequest::Start => {
                if attached.as_ref().is_none_or(|task| task.is_finished()) {
                    attached = start_once(&config, &land).await;
                }
            }
            StartRequest::Restart => {
                if let Some(mut task) = attached.take() {
                    if !task.is_finished()
                        && let Ok(config) = &config
                    {
                        let restarting = restart(config, land.clone());
                        tokio::pin!(restarting);
                        tokio::select! {
                            biased;
                            _ = &mut task => {
                                // The attached run already ended (e.g. Manual stop during a slow
                                // shell read) and landed its own terminal event. Drop the in-flight
                                // Restart immediately so it cannot land a stale event after a
                                // subsequent "Start server".
                            }
                            outcome = &mut restarting => {
                                match outcome {
                                    Ok(()) => attached = Some(task),
                                    Err(ended @ (StartEvent::Stopped | StartEvent::AnotherRelease(_))) => {
                                        task.abort();
                                        land(ended);
                                    }
                                    Err(ended) => {
                                        attached = Some(task);
                                        land(ended);
                                    }
                                }
                            }
                        }
                    } else if !task.is_finished() {
                        attached = Some(task);
                    }
                }
            }
        }
    }
}

async fn start_once(
    config: &Result<StartConfig, anyhow::Error>,
    land: &Land,
) -> Option<tokio::task::JoinHandle<()>> {
    match config {
        Ok(config) => match attach(config, land.clone()).await {
            // The client that has just attached is the run's, which lasts until the window ends it, the
            // start fails, or the Server leaves it nothing to draw from.
            Ok(client) => Some(tokio::spawn(crate::run::run(
                client,
                config.clone(),
                land.clone(),
            ))),
            Err(ended) => {
                land(ended);
                None
            }
        },
        Err(error) => {
            land(StartEvent::Failed(StartFailure::unconfigured(error)));
            None
        }
    }
}

/// Builds the [`ManagedClientConfig`] used for a launch or replacement, attaching the shell-environment reader on Unix.
fn client_for_launch(
    config: &StartConfig,
    #[cfg_attr(
        not(unix),
        allow(
            unused_variables,
            reason = "only Unix attaches a shell environment source"
        )
    )]
    land: &Land,
) -> ManagedClientConfig {
    #[cfg_attr(
        not(unix),
        allow(unused_mut, reason = "only Unix attaches a shell environment source")
    )]
    let mut client = config.client.clone();
    #[cfg(unix)]
    if let Some(shell_env) = &config.shell_env
        && !shell_env.is_terminal()
    {
        let report_land = land.clone();
        client = client.with_server_environment_source(Arc::new(
            crate::shell_env::DesktopShellEnvironment::new(shell_env.clone(), move |outcome| {
                report_land(StartEvent::ShellEnvironment(outcome));
            }),
        ));
    }
    client
}

/// One start: the Channel's Server attached to, started first where none is ready, its stages landed as the connect
/// reaches each. Where it attaches to none, what it came to instead: [`StartEvent::Failed`], [`StartEvent::Stopped`]
/// or [`StartEvent::AnotherRelease`].
pub async fn attach(config: &StartConfig, land: Land) -> Result<ManagedClient, StartEvent> {
    if !config.carried.is_file() {
        let cause = Cause::Missing {
            carried: config.carried.clone(),
        };
        return Err(StartEvent::Failed(StartFailure::new(
            cause,
            None,
            Some(&config.client),
        )));
    }
    let client = client_for_launch(config, &land);
    ManagedClient::connect_reporting(client.for_app(), |stage| {
        land(StartEvent::Stage(stage));
    })
    .await
    .map_err(|error| of_connect(&error, &config.client))
}

/// One Restart: reads the shell's environment while the old Server still serves, stops it as a replacement, and
/// launches the carried `shaman` at once, landing each [`RestartStage`] as it is reached.
pub async fn restart(config: &StartConfig, land: Land) -> Result<(), StartEvent> {
    if !config.carried.is_file() {
        let cause = Cause::Missing {
            carried: config.carried.clone(),
        };
        return Err(StartEvent::RestartFailed {
            failure: StartFailure::new(cause, None, Some(&config.client)),
            stopped_old_server: false,
        });
    }
    let client = client_for_launch(config, &land);
    let stopped_old_server = Arc::new(AtomicBool::new(false));
    let stopped_flag = Arc::clone(&stopped_old_server);
    shaman_managed_client::restart_server(&client, move |stage| {
        if stage == RestartStage::Launching {
            stopped_flag.store(true, Ordering::Release);
        }
        land(StartEvent::RestartStage(stage));
    })
    .await
    .map(|_| ())
    .map_err(|error| match of_connect(&error, &config.client) {
        StartEvent::Failed(failure) => StartEvent::RestartFailed {
            failure,
            stopped_old_server: stopped_old_server.load(Ordering::Acquire),
        },
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use shaman_managed_client::AnotherRelease;

    use super::*;

    #[test]
    fn a_carried_shaman_that_is_missing_fails_the_start_before_anything_is_reached() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-missing").unwrap();
        let carried = state.path().join("no-shaman-here");
        let config = StartConfig::new(client, &carried);
        let stages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let stages_for_land = Arc::clone(&stages);
        let ended = runtime
            .block_on(attach(
                &config,
                Arc::new(move |event| {
                    stages_for_land.lock().unwrap().push(format!("{event:?}"));
                }),
            ))
            .err()
            .expect("nothing to start");
        let StartEvent::Failed(failure) = ended else {
            panic!("{ended:?}");
        };
        assert_eq!(failure.cause, Cause::Missing { carried });
        assert!(
            stages.lock().unwrap().is_empty(),
            "{:?}",
            stages.lock().unwrap()
        );
    }

    #[test]
    fn a_manual_stop_during_the_connect_ends_the_start_as_stopped() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-886-stopped").unwrap();
        let stopped = anyhow::Error::new(StoppedDuringLaunch {
            instance_id: uuid::Uuid::nil(),
        });
        assert!(matches!(of_connect(&stopped, &client), StartEvent::Stopped));
    }

    #[test]
    fn a_connect_that_meets_another_release_says_which_and_keeps_none_of_its_words() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-886-another").unwrap();
        let met = StartupError::standing_in(
            StartupFailure::WireDiffers,
            AnotherRelease::Updated.in_a_terminal(),
        );
        assert!(matches!(
            of_connect(&anyhow::Error::new(met), &client),
            StartEvent::AnotherRelease(AnotherRelease::Updated)
        ));
    }

    #[test]
    fn a_failure_the_connect_names_keeps_none_of_its_words() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-named").unwrap();
        let exited = StartupError::standing_in(StartupFailure::Exited, "it exited, and said so");
        let StartEvent::Failed(failure) = of_connect(&anyhow::Error::new(exited), &client) else {
            panic!("a failure");
        };
        assert_eq!(
            (failure.cause, failure.error),
            (Cause::Startup(StartupFailure::Exited), None)
        );
    }

    #[test]
    fn a_failure_of_no_kind_the_connect_names_keeps_what_it_said() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-unnamed").unwrap();
        let error = anyhow::anyhow!("the channel's state directory is gone");
        let failure = StartFailure::of_connect(&error, &client);
        assert_eq!(failure.cause, Cause::Unexplained);
        assert_eq!(
            failure.error.as_deref(),
            Some("the channel's state directory is gone")
        );
    }

    #[test]
    fn a_log_is_offered_only_where_there_is_one() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-log").unwrap();
        let failure = StartFailure::new(Cause::Unexplained, None, Some(&client));
        assert_eq!((failure.log, failure.log_tail), (None, None));
        std::fs::create_dir_all(client.state_dir()).unwrap();
        std::fs::write(client.server_log_path(), "the server said this\n").unwrap();
        let failure = StartFailure::new(Cause::Unexplained, None, Some(&client));
        assert_eq!(failure.log, Some(client.server_log_path()));
        assert_eq!(failure.log_tail.as_deref(), Some("the server said this"));
    }

    #[test]
    fn a_restart_with_a_missing_carried_shaman_fails_without_reporting_stages() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-889-missing").unwrap();
        let carried = state.path().join("no-shaman-here");
        let config = StartConfig::new(client, &carried);
        let stages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let stages_for_land = Arc::clone(&stages);
        let ended = runtime
            .block_on(restart(
                &config,
                Arc::new(move |event| {
                    stages_for_land.lock().unwrap().push(format!("{event:?}"));
                }),
            ))
            .expect_err("nothing to restart");
        let StartEvent::RestartFailed {
            failure,
            stopped_old_server,
        } = ended
        else {
            panic!("{ended:?}");
        };
        assert_eq!(failure.cause, Cause::Missing { carried });
        assert!(!stopped_old_server);
        assert!(stages.lock().unwrap().is_empty());
    }
}
