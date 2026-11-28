//! The Server's start: finding the Channel's Server, starting the `shaman` the app carries where none is ready, and
//! attaching to it.
//!
//! The start belongs to the process, not to a window (seam 3): one [`ServerStart`] runs a tokio runtime on a thread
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
    /// Everything the start said of it, as the TUI prints it.
    pub details: String,
    /// The Channel's `server.log`, where there is a Channel to have one.
    pub log: Option<PathBuf>,
    /// The last of that log, where it holds anything.
    pub log_tail: Option<String>,
}

/// Why a start failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// There is no `shaman` where the app carries it.
    Missing { carried: PathBuf },
    /// The connect found no Server to attach to, for a reason it names.
    Startup(StartupFailure),
    /// Anything else, in the words of its first line.
    Other(String),
}

impl StartFailure {
    fn of(error: &anyhow::Error, client: Option<&ManagedClientConfig>) -> StartFailure {
        let cause = match error.downcast_ref::<StartupError>() {
            Some(startup) => Cause::Startup(startup.failure()),
            None => Cause::Other(first_line(&error.to_string())),
        };
        StartFailure {
            cause,
            details: format!("{error:#}"),
            log: client.map(ManagedClientConfig::server_log_path),
            log_tail: client.and_then(ManagedClientConfig::server_log_tail),
        }
    }
}

fn first_line(message: &str) -> String {
    message.lines().next().unwrap_or_default().trim().to_owned()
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
                        land(StartEvent::Failed(StartFailure::of(&error.into(), None)));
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
                    land(StartEvent::Failed(StartFailure::of(error, None)));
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
        return Err(StartFailure {
            cause: Cause::Missing {
                carried: config.carried.clone(),
            },
            details: format!("There is no shaman at {}.", config.carried.display()),
            log: Some(config.client.server_log_path()),
            log_tail: config.client.server_log_tail(),
        });
    }
    ManagedClient::connect_reporting(config.client.clone(), |stage| {
        land(StartEvent::Stage(stage));
    })
    .await
    .map_err(|error| StartFailure::of(&error, Some(&config.client)))
}

/// Lands everything the attached Server says. A stream that fails before the Server has answered fails the start.
async fn follow(mut client: ManagedClient, config: StartConfig, land: Land) {
    let mut answered = false;
    while let Some(event) = client.next().await {
        match event {
            ManagedEvent::Fatal(message) if !answered => {
                let error = anyhow::anyhow!(message);
                land(StartEvent::Failed(StartFailure::of(
                    &error,
                    Some(&config.client),
                )));
                return;
            }
            event => {
                answered |= matches!(event, ManagedEvent::Connected(_));
                land(StartEvent::Server(Box::new(event)));
            }
        }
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
    fn a_failure_of_no_kind_the_connect_names_is_told_in_its_first_line() {
        let error = anyhow::anyhow!("the channel's state directory is gone\nand more besides");
        let failure = StartFailure::of(&error, None);
        assert_eq!(
            failure.cause,
            Cause::Other("the channel's state directory is gone".to_owned())
        );
        assert_eq!(
            failure.details,
            "the channel's state directory is gone\nand more besides"
        );
        assert_eq!(failure.log, None);
    }
}
