//! The Server's start: finding the Channel's Server, starting the `shaman` the app carries where none is ready, and
//! attaching to it.
//!
//! The start belongs to the process, not to a window, since the process holds only what there is one of however many
//! windows are open, and nothing a window shows: one [`ServerStart`] runs a tokio runtime on a thread
//! of its own, and a window asks it for a start through the [`StartRequests`] it holds. Each [`StartEvent`] crosses
//! back to the window through the one function that lands it there, which the executable calls from
//! `AppHandle::update` and a test calls directly. Nothing here retries by itself: a start that fails stays failed
//! until it is asked for again.
//!
//! Public, and hidden from the docs, for the Server-backed tests alone, whose test executable is also the `shaman`
//! the app starts. It names no Rune type.

use std::path::PathBuf;
use std::sync::Arc;

use shaman_managed_client::{
    ConnectStage, ManagedClient, ManagedClientConfig, ManagedEvent, StartupError, StartupFailure,
    StoppedDuringLaunch,
};
use tokio::sync::mpsc;

/// What a start reaches the Channel's Server with.
#[derive(Clone, Debug)]
pub struct StartConfig {
    client: ManagedClientConfig,
    carried: PathBuf,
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
        }
    }
}

/// What a start says to the window as it goes.
#[derive(Debug)]
pub enum StartEvent {
    /// How far the connect has come.
    Stage(ConnectStage),
    /// The start failed, and nothing retries it by itself.
    Failed(StartFailure),
    /// What the attached Server said: first that it answered, then its Settings, then the rest.
    Server(Box<ManagedEvent>),
}

/// A start that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartFailure {
    pub cause: Cause,
    /// What the start said of it, where its cause is one the window has no sentence of its own for: shown in the
    /// failure's disclosure and copied with it. A cause the window says in its own words keeps nothing more, since
    /// the launcher's words for it are an engineer's (a wire that differs is told in version numbers).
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
    /// The Channel's Server was stopped while the start was under way.
    Stopped,
    /// The Server attached to stopped answering before its Settings arrived.
    Lost,
    /// A failure the start has no name for, which [`StartFailure::error`] says.
    Unexplained,
}

impl StartFailure {
    /// A start that failed for `cause` on the Channel `client` reaches, the start having said `error` of it.
    fn new(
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

    /// A start that could not tell what to start from, for `error`.
    pub(crate) fn unconfigured(error: &anyhow::Error) -> StartFailure {
        StartFailure::new(Cause::Unconfigured, Some(format!("{error:#}")), None)
    }

    /// A connect's failure, by what it names of it.
    pub(crate) fn of_connect(error: &anyhow::Error, client: &ManagedClientConfig) -> StartFailure {
        if let Some(startup) = error.downcast_ref::<StartupError>() {
            return StartFailure::new(Cause::Startup(startup.failure()), None, Some(client));
        }
        if error.downcast_ref::<StoppedDuringLaunch>().is_some() {
            return StartFailure::new(Cause::Stopped, None, Some(client));
        }
        StartFailure::new(Cause::Unexplained, Some(format!("{error:#}")), Some(client))
    }
}

/// What a window asks of the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartRequest {
    /// Start afresh, as "Try again" asks. One already attached is not started again.
    Start,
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

/// Starts at once, and again at each request while none is attached, until the window's requests end.
async fn serve(
    config: Result<StartConfig, anyhow::Error>,
    mut requests: ReceivedRequests,
    land: Land,
) {
    let mut attached: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        if attached.as_ref().is_none_or(|task| task.is_finished()) {
            attached = match &config {
                Ok(config) => match attach(config, &*land).await {
                    Ok(client) => Some(tokio::spawn(follow(client, config.clone(), land.clone()))),
                    Err(failure) => {
                        land(StartEvent::Failed(failure));
                        None
                    }
                },
                Err(error) => {
                    land(StartEvent::Failed(StartFailure::unconfigured(error)));
                    None
                }
            };
        }
        match requests.0.recv().await {
            Some(StartRequest::Start) => {}
            None => return,
        }
    }
}

/// One start: the Channel's Server attached to, started first where none is ready, its stages landed as the connect
/// reaches each.
pub async fn attach(
    config: &StartConfig,
    land: &(dyn Fn(StartEvent) + Send + Sync),
) -> Result<ManagedClient, StartFailure> {
    if !config.carried.is_file() {
        let cause = Cause::Missing {
            carried: config.carried.clone(),
        };
        return Err(StartFailure::new(cause, None, Some(&config.client)));
    }
    ManagedClient::connect_reporting(config.client.clone(), |stage| {
        land(StartEvent::Stage(stage));
    })
    .await
    .map_err(|error| StartFailure::of_connect(&error, &config.client))
}

/// Lands everything the attached Server says. Until its Settings have arrived the start is not over, so a Server that
/// stops, or a stream that fails or ends, before then fails the start rather than leaving the window starting.
async fn follow(mut client: ManagedClient, config: StartConfig, land: Land) {
    let mut attached = false;
    let failed = |cause, error| {
        land(StartEvent::Failed(StartFailure::new(
            cause,
            error,
            Some(&config.client),
        )));
    };
    while let Some(event) = client.next().await {
        match event {
            // The only stop a client is told of: a replacement is followed to the Server that replaces it.
            ManagedEvent::ServerShutdown(_) if !attached => return failed(Cause::Stopped, None),
            ManagedEvent::Fatal(message) if !attached => return failed(Cause::Lost, Some(message)),
            event => {
                attached |= matches!(event, ManagedEvent::SettingsSnapshot(_));
                land(StartEvent::Server(Box::new(event)));
            }
        }
    }
    if !attached {
        failed(Cause::Lost, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_carried_shaman_that_is_missing_fails_the_start_before_anything_is_reached() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-missing").unwrap();
        let carried = state.path().join("no-shaman-here");
        let config = StartConfig::new(client, &carried);
        let stages = std::sync::Mutex::new(Vec::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let failure = runtime
            .block_on(attach(&config, &|event| {
                stages.lock().unwrap().push(format!("{event:?}"));
            }))
            .err()
            .expect("nothing to start");
        assert_eq!(failure.cause, Cause::Missing { carried });
        assert!(
            stages.lock().unwrap().is_empty(),
            "{:?}",
            stages.lock().unwrap()
        );
    }

    #[test]
    fn a_failure_the_connect_names_keeps_none_of_its_words() {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-named").unwrap();
        let stopped = anyhow::Error::new(StoppedDuringLaunch {
            instance_id: uuid::Uuid::nil(),
        });
        let failure = StartFailure::of_connect(&stopped, &client);
        assert_eq!((failure.cause, failure.error), (Cause::Stopped, None));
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
}
