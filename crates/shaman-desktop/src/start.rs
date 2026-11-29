//! The Server's start: finding the Channel's Server, starting the `shaman` the app carries where none is ready, and
//! attaching to it.
//!
//! The start belongs to the process, not to a window, since the process holds only what there is one of however many
//! windows are open, and nothing a window shows: one [`ServerStart`] runs a tokio runtime on a thread of its own, and
//! a window asks it for a start through the [`StartRequests`] it holds. Each [`StartEvent`] crosses back to the window
//! through the one function that lands it there, which the executable calls from `AppHandle::update` and a test calls
//! directly. The start itself retries nothing: one that fails stays failed until it is asked for again. It lasts until
//! the Server's Settings have arrived, within the attach limit, and a Server lost between answering and its first
//! Settings is followed through the client's own recovery, which may launch the carried `shaman` again on its backoff
//! for a Server that crashed, within that limit, but neither replaces a Server of another release nor passes a Manual
//! stop. What that recovery comes to decides the start. Once the Settings have arrived the start hands its client over
//! to the run ([`crate::run`]), on the same thread, which drives the window's model from there. A Manual stop and a
//! Server of another release are not failures: whenever either lands, starting or attached, the start says so and lets
//! go of its client, which then neither starts the Server again nor replaces it.
//!
//! Public, and hidden from the docs, for the Server-backed tests alone, whose test executable is also the `shaman`
//! the app starts. It names no Rune type.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use shaman_client_runtime::RuntimeTimings;
use shaman_managed_client::{
    AnotherRelease, ConnectStage, ManagedClient, ManagedClientConfig, ManagedEvent, StartupError,
    StartupFailure, StoppedDuringLaunch,
};
use tokio::sync::mpsc;

use crate::run::{Handed, Replier};

/// How long a start waits, once a Server has been attached to, for its Settings: as long as the connect waits for a
/// Server to be ready.
const ATTACH_LIMIT: Duration = Duration::from_secs(15);

/// What a start reaches the Channel's Server with.
#[derive(Clone, Debug)]
pub struct StartConfig {
    client: ManagedClientConfig,
    carried: PathBuf,
    attach_limit: Duration,
    runtime: RuntimeTimings,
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
        }
    }

    /// Bounds how long a start waits, once its connect has returned, for the Server's Settings, past which it fails;
    /// injectable so a test meets it in milliseconds.
    pub fn with_attach_limit(mut self, limit: Duration) -> StartConfig {
        self.attach_limit = limit;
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
    /// What the attached Server said before the run took its client over: first that it answered, then its Settings.
    Server(Box<ManagedEvent>),
    /// The start handed its client over to the run, the Server's Settings having arrived: the one route every reply
    /// the window's model makes takes back to it, to every event the run hands the window and for every act of its
    /// reader.
    Running(Replier),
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
            StartEvent::Server(event) => formatter.debug_tuple("Server").field(event).finish(),
            StartEvent::Running(_) => formatter.write_str("Running"),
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
    /// The Channel's Server is of another release, as the connect told it, where the window says so as a failure: in a
    /// development build, whose `shaman` was built apart from it.
    AnotherRelease(AnotherRelease),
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
                    Ok(client) => Some(tokio::spawn(serve_attached(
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
            };
        }
        match requests.0.recv().await {
            Some(StartRequest::Start) => {}
            None => return,
        }
    }
}

/// One start: the Channel's Server attached to, started first where none is ready, its stages landed as the connect
/// reaches each. Where it attaches to none, what it came to instead: [`StartEvent::Failed`], [`StartEvent::Stopped`]
/// or [`StartEvent::AnotherRelease`].
pub async fn attach(
    config: &StartConfig,
    land: &(dyn Fn(StartEvent) + Send + Sync),
) -> Result<ManagedClient, StartEvent> {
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
    ManagedClient::connect_reporting(config.client.clone(), |stage| {
        land(StartEvent::Stage(stage));
    })
    .await
    .map_err(|error| of_connect(&error, &config.client))
}

/// Follows the Server `client` attached to until its Settings have arrived, then hands it over to the run, which
/// lasts until the window ends it or the Server leaves it nothing to draw from.
async fn serve_attached(client: ManagedClient, config: StartConfig, land: Land) {
    if let Some(client) = until_attached(client, &config, &land).await {
        crate::run::run(client, config.runtime, land).await;
    }
}

/// What the attached Server says, one event at a time: a [`ManagedClient`], or a test's stand-in for one.
trait Events: Send + 'static {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<ManagedEvent>> + Send + '_>>;
}

impl Events for ManagedClient {
    fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<ManagedEvent>> + Send + '_>> {
        Box::pin(ManagedClient::next(self))
    }
}

/// Lands what the attached Server says until its Settings have arrived, and hands `events` back then, for the run.
/// Until then the start is not over, and lasts at most [`StartConfig::with_attach_limit`], past which it fails. A
/// Server lost before then (the client setting out to recover it) is followed through that recovery: a client always
/// says it is recovering before saying what recovery found, a Server of another release or the Channel stopped by
/// hand, and those are what decide the start, as a Server that answers afresh with its Settings does. A stream that
/// fails or ends fails the start. A Manual stop, or a Server of another release, ends it, and says which. A start that
/// ends lets go of `events`, which for a [`ManagedClient`] ends the recovery it would otherwise keep up, launching
/// Servers on its backoff for as long as it is held.
async fn until_attached<E: Events>(mut events: E, config: &StartConfig, land: &Land) -> Option<E> {
    let failed = |cause| {
        land(StartEvent::Failed(StartFailure::new(
            cause,
            None,
            Some(&config.client),
        )));
        None
    };
    let deadline = tokio::time::Instant::now() + config.attach_limit;
    loop {
        // A Server of another release whose successor is not ready by the limit fails here as lost too, and "Try
        // again" then replaces that successor as any launch replaces a Server of another build.
        let Ok(event) = tokio::time::timeout_at(deadline, events.next()).await else {
            return failed(Cause::Lost);
        };
        match event {
            Some(ManagedEvent::ServerShutdown(_)) => {
                land(StartEvent::Stopped);
                return None;
            }
            Some(ManagedEvent::AnotherRelease(release)) => {
                land(StartEvent::AnotherRelease(release));
                return None;
            }
            // Recovering says nothing yet of what recovery finds, which the start waits for within its limit.
            Some(ManagedEvent::Recovering(_)) => {}
            // What a lost stream says is a client's words for an engineer: the window says it in its own.
            Some(ManagedEvent::Fatal(_)) | None => return failed(Cause::Lost),
            Some(event) => {
                let attached = matches!(event, ManagedEvent::SettingsSnapshot(_));
                land(StartEvent::Server(Box::new(event)));
                // Attached: what the Server says from here is the run's to hand the window's model.
                if attached {
                    return Some(events);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};

    use shaman_managed_client::{AnotherRelease, RecoveryStatus};
    use shaman_protocol::{
        Health, LifecycleState, ServerIdentity, ServerShutdown, SettingsSnapshot, ShutdownReason,
    };

    use super::*;
    use crate::testing::RELEASES;

    /// A stand-in for the attached Server's client: it says `said`, then ends where `ends` and otherwise says nothing
    /// more for ever, and tells whether it was let go of.
    struct Scripted {
        said: VecDeque<ManagedEvent>,
        ends: bool,
        dropped: Arc<AtomicBool>,
    }

    impl Events for Scripted {
        fn next(&mut self) -> Pin<Box<dyn Future<Output = Option<ManagedEvent>> + Send + '_>> {
            Box::pin(async move {
                match self.said.pop_front() {
                    Some(event) => Some(event),
                    None if self.ends => None,
                    None => std::future::pending().await,
                }
            })
        }
    }

    impl Drop for Scripted {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    fn answered() -> ManagedEvent {
        ManagedEvent::Connected(Health::new(
            ServerIdentity {
                instance_id: uuid::Uuid::nil(),
                pid: 1,
                protocol_version: shaman_protocol::PROTOCOL_VERSION,
                build_identity: "shaman-build-v1:test".to_owned(),
            },
            LifecycleState::Ready,
        ))
    }

    fn settings() -> ManagedEvent {
        ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())
    }

    /// What `until_attached` landed of a Server that said `said` and then ended where `ends`, with an attach limit of
    /// a few milliseconds; whether it let go of the client; and, where it handed the client back for the run, how much
    /// of what the Server said it left unread there.
    fn followed(said: Vec<ManagedEvent>, ends: bool) -> (Vec<StartEvent>, bool, Option<usize>) {
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858-follow").unwrap();
        let config = StartConfig::new(client, state.path().join("shaman"))
            .with_attach_limit(Duration::from_millis(20));
        let dropped = Arc::new(AtomicBool::new(false));
        let events = Scripted {
            said: said.into(),
            ends,
            dropped: dropped.clone(),
        };
        let landed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = landed.clone();
        let land: Land = Arc::new(move |event| kept.lock().unwrap().push(event));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let handed_back = runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_millis(200),
                until_attached(events, &config, &land),
            )
            .await
            .expect("the start ends or attaches within its limit")
        });
        drop(runtime);
        let landed = std::mem::take(&mut *landed.lock().unwrap());
        let let_go = dropped.load(Ordering::Acquire);
        (landed, let_go, handed_back.map(|events| events.said.len()))
    }

    fn failed_for(landed: &[StartEvent]) -> Option<&Cause> {
        match landed.last()? {
            StartEvent::Failed(failure) => Some(&failure.cause),
            _ => None,
        }
    }

    /// Whether the window was told the Server answered, and then that the start failed, and nothing between: what
    /// ended the start was not passed on to the window, nor waited out.
    fn answered_then_failed(landed: &[StartEvent]) -> bool {
        matches!(
            landed,
            [StartEvent::Server(answer), StartEvent::Failed(_)]
                if matches!(**answer, ManagedEvent::Connected(_))
        )
    }

    fn manual_stop() -> ManagedEvent {
        ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id: uuid::Uuid::nil(),
            reason: ShutdownReason::Manual,
        })
    }

    fn recovering() -> ManagedEvent {
        ManagedEvent::Recovering(RecoveryStatus {
            attempt: 1,
            retry_in: Duration::ZERO,
            unreachable: None,
        })
    }

    #[test]
    fn a_server_stopped_between_answering_and_its_settings_ends_the_start_as_stopped() {
        let (landed, let_go, _) = followed(vec![answered(), manual_stop()], false);
        assert!(
            matches!(&landed[..], [StartEvent::Server(_), StartEvent::Stopped]),
            "{landed:?}"
        );
        assert!(let_go);
    }

    #[test]
    fn once_the_settings_have_arrived_the_client_is_handed_on_with_what_it_has_not_said() {
        // What follows the Settings, a stop among it, is the run's to read: `run`'s tests say what it makes of it.
        let said = vec![answered(), settings(), recovering(), manual_stop()];
        let (landed, let_go, unread) = followed(said, false);
        assert!(
            matches!(
                &landed[..],
                [StartEvent::Server(answer), StartEvent::Server(settings)]
                    if matches!(**answer, ManagedEvent::Connected(_))
                        && matches!(**settings, ManagedEvent::SettingsSnapshot(_))
            ),
            "{landed:?}"
        );
        assert!(!let_go, "the client is held, for the run");
        assert_eq!(unread, Some(2));
    }

    #[test]
    fn a_server_lost_before_its_settings_is_followed_through_recovery_within_the_attach_limit() {
        // Recovery that comes to nothing within the limit fails the start, and is let go of.
        let (landed, let_go, _) = followed(vec![answered(), recovering()], false);
        assert_eq!(failed_for(&landed), Some(&Cause::Lost), "{landed:?}");
        assert!(answered_then_failed(&landed), "{landed:?}");
        assert!(let_go, "the client, and with it its recovery, is let go of");
        // Recovery that finds a Server, which answers afresh with its Settings, attaches.
        let said = vec![answered(), recovering(), answered(), settings()];
        let (landed, _, _) = followed(said, false);
        assert_eq!(landed.len(), 3, "{landed:?}");
        assert!(
            matches!(
                landed.last(),
                Some(StartEvent::Server(event))
                    if matches!(**event, ManagedEvent::SettingsSnapshot(_))
            ),
            "{landed:?}"
        );
    }

    #[test]
    fn a_stream_that_fails_or_ends_before_the_settings_fails_the_start() {
        let fatal = ManagedEvent::Fatal("server sent unknown event type 'future_event'".to_owned());
        let (landed, _, _) = followed(vec![answered(), fatal], false);
        assert_eq!(failed_for(&landed), Some(&Cause::Lost), "{landed:?}");
        assert!(answered_then_failed(&landed), "{landed:?}");
        let Some(StartEvent::Failed(failure)) = landed.last() else {
            unreachable!()
        };
        assert_eq!(failure.error, None, "a lost stream's words are not kept");
        let (landed, _, _) = followed(vec![answered()], true);
        assert_eq!(failed_for(&landed), Some(&Cause::Lost), "{landed:?}");
    }

    #[test]
    fn what_recovery_finds_before_the_settings_decides_the_start() {
        // As a client says it: recovering first, then what recovery found.
        for release in RELEASES {
            let said = vec![
                answered(),
                recovering(),
                ManagedEvent::AnotherRelease(release),
            ];
            let (landed, let_go, _) = followed(said, false);
            assert!(
                matches!(&landed[..], [StartEvent::Server(_), StartEvent::AnotherRelease(r)] if *r == release),
                "{landed:?}"
            );
            assert!(let_go, "the client is let go of, and replaces nothing");
        }
        let (landed, let_go, _) = followed(vec![answered(), recovering(), manual_stop()], false);
        assert!(
            matches!(&landed[..], [StartEvent::Server(_), StartEvent::Stopped]),
            "{landed:?}"
        );
        assert!(let_go, "the client is let go of, and starts nothing");
    }

    #[test]
    fn a_server_that_goes_quiet_before_its_settings_fails_the_start_at_the_attach_limit() {
        let (landed, let_go, _) = followed(vec![answered()], false);
        assert_eq!(failed_for(&landed), Some(&Cause::Lost), "{landed:?}");
        assert!(let_go);
    }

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
        let ended = runtime
            .block_on(attach(&config, &|event| {
                stages.lock().unwrap().push(format!("{event:?}"));
            }))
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
}
