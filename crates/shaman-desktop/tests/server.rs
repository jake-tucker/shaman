//! The app's start against real Servers, each on a Channel of the test's own: a Server in this process it attaches to
//! without replacing it, one it starts where none is ready, one that exits before it is ready, and one stopped by its
//! user under the app, which starts another only when asked.
//!
//! The `shaman` the app carries is this test's own executable, which serves as `shaman __server` would when it is
//! launched so: a Server of Shaman's own, in that process, whose one Provider starts no Session. So a start here is a
//! real launch, of an executable carrying the same build as the Server this process runs, as the app's and the TUI's
//! `shaman` are one build. That is why this test has a harness of its own: libtest takes no `__server`. It answers
//! nextest's `--list --format terse` and runs a test named with `--exact`, which is all nextest and `cargo test` ask.
//!
//! None of these serves the `debug` or the release Channel, since a Server on those belongs to the person at the
//! machine.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use shaman::{
    IdentityStoreChoice, LastStop,
    managed_client::{
        ConnectStage, ManagedClientConfig, ManagedEvent, ServerStatus, ServerStop, StartupFailure,
        server_status, stop_server,
    },
    protocol::{AgentSelection, Health, ProviderId},
    provider::{
        ErrandFuture, ProviderErrand, ProviderError, ProviderFuture, ProviderModelDiscovery,
        ProviderRuntime, ProviderSessionConnection, ProviderSessionRequest,
    },
    server::{self, ServerConfig, ServerTimings, ShutdownSignals},
};
use shaman_client_runtime::{Reply, Whereabouts};
use shaman_desktop::run::Replier;
use shaman_desktop::start::{
    Cause, ServerStart, StartConfig, StartEvent, StartRequest, StartRequests,
};

/// The marker `src/main.rs` gives Shaman's executable, so a Server this executable runs, in this process or another,
/// is of its build, and the build is read without hashing the whole of it.
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__shaman"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".shaman"))]
static BUILD_ID: [u8; 32] = shaman_build_id::generate!();

/// How long a test waits for anything it must see.
const PROGRESS_DEADLINE: Duration = Duration::from_secs(20);

/// Set in a launched Server's environment, has it exit before it serves, saying [`EXIT_MESSAGE`].
const EXIT_VARIABLE: &str = "SHAMAN_DESKTOP_TEST_SERVER_EXITS";
const EXIT_MESSAGE: &str = "this shaman exits before it serves";

const TESTS: &[(&str, fn())] = &[
    (
        "attaches_to_a_server_of_its_own_build_without_replacing_it",
        attaches_to_a_server_of_its_own_build_without_replacing_it,
    ),
    (
        "starts_the_carried_shaman_where_no_server_is_ready",
        starts_the_carried_shaman_where_no_server_is_ready,
    ),
    (
        "a_carried_shaman_that_exits_fails_the_start_with_its_log_until_asked_again",
        a_carried_shaman_that_exits_fails_the_start_with_its_log_until_asked_again,
    ),
    (
        "a_manual_stop_stands_stopped_until_start_server_launches_another",
        a_manual_stop_stands_stopped_until_start_server_launches_another,
    ),
    (
        "a_start_let_go_of_as_its_window_closes_leaves_the_server_it_launched_running",
        a_start_let_go_of_as_its_window_closes_leaves_the_server_it_launched_running,
    ),
];

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.split_first() {
        Some((first, rest)) if first == "__server" => serve(rest),
        _ => run(&arguments),
    }
}

/// What a run of the tests was asked for, as libtest takes it.
#[derive(Default)]
struct Asked<'a> {
    list: bool,
    ignored: bool,
    exact: bool,
    filters: Vec<&'a str>,
}

/// Reads what nextest and `cargo test` pass, refusing anything else rather than running nothing and passing: a filter
/// is a bare word, and the flags are `--list`, `--format terse`, `--ignored`, `--include-ignored`, `--exact`,
/// `--nocapture`, `--quiet`, `--show-output` and `--test-threads N`, each of which this harness, running its tests
/// one after another with their output shown, can honour.
fn asked(arguments: &[String]) -> Result<Asked<'_>, String> {
    let mut asked = Asked::default();
    let mut arguments = arguments.iter().map(String::as_str);
    while let Some(argument) = arguments.next() {
        let (flag, attached) = match argument.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (argument, None),
        };
        let mut value = || attached.or_else(|| arguments.next());
        match flag {
            "--list" => asked.list = true,
            "--ignored" => asked.ignored = true,
            "--exact" => asked.exact = true,
            "--include-ignored" | "--nocapture" | "--quiet" | "-q" | "--show-output" => {}
            "--format" => match value() {
                Some("terse") => {}
                other => return Err(format!("--format {other:?} is not one this harness writes")),
            },
            "--test-threads" => match value().map(str::parse::<usize>) {
                Some(Ok(_)) => {}
                other => return Err(format!("--test-threads takes a number, not {other:?}")),
            },
            filter if !filter.starts_with('-') => asked.filters.push(filter),
            unknown => return Err(format!("this harness does not take {unknown:?}")),
        }
    }
    Ok(asked)
}

/// Lists or runs the tests as libtest would: `--list` names each (and with `--ignored`, none, since none is ignored),
/// and otherwise each test a filter matches runs, every one where there is no filter.
fn run(arguments: &[String]) -> ExitCode {
    let asked = match asked(arguments) {
        Ok(asked) => asked,
        Err(refused) => {
            eprintln!("{refused}");
            return ExitCode::from(2);
        }
    };
    if asked.list {
        if !asked.ignored {
            for (name, _) in TESTS {
                println!("{name}: test");
            }
        }
        return ExitCode::SUCCESS;
    }
    if asked.ignored {
        return ExitCode::SUCCESS;
    }
    let chosen = |name: &str| {
        asked.filters.is_empty()
            || asked.filters.iter().any(|filter| {
                if asked.exact {
                    name == *filter
                } else {
                    name.contains(filter)
                }
            })
    };
    let mut failed = Vec::new();
    for (name, test) in TESTS.iter().filter(|(name, _)| chosen(name)) {
        println!("test {name} ...");
        if catch_unwind(AssertUnwindSafe(test)).is_err() {
            failed.push(*name);
        }
    }
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        println!("failed: {failed:?}");
        ExitCode::from(101)
    }
}

/// Serves the Channel the launcher names, as `shaman __server` does, until the Server is stopped.
fn serve(arguments: &[String]) -> ExitCode {
    if std::env::var_os(EXIT_VARIABLE).is_some() {
        eprintln!("{EXIT_MESSAGE}");
        return ExitCode::FAILURE;
    }
    // The flags the launcher passes (`launcher.rs`'s `spawn_detached`, which `src/main.rs`'s `__server` takes), and
    // no other: one this does not know fails the start, so the two cannot drift apart unseen.
    let mut flags = std::collections::BTreeMap::new();
    for pair in arguments.chunks(2) {
        let [flag, value] = pair else {
            panic!("launched with {:?} and no value", pair[0]);
        };
        let known = [
            "--state-dir",
            "--data-dir",
            "--channel",
            "--config-dir",
            "--last-stop",
            "--identity-store",
            "--election-handoff-ms",
        ];
        assert!(
            known.contains(&flag.as_str()),
            "launched with {flag:?}, which this Server does not take"
        );
        flags.insert(flag.as_str(), value.clone());
    }
    let required = |name: &str| {
        flags
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("launched without {name}"))
    };
    let mut config = ServerConfig::new(required("--state-dir"), required("--channel"))
        .expect("the launcher names a Channel")
        .with_data_dir(required("--data-dir"))
        .launched_into_existing_dirs();
    if let Some(config_dir) = flags.get("--config-dir") {
        config = config.with_config_dir(config_dir);
    }
    if let Some(last_stop) = flags.get("--last-stop") {
        config = config.launched_after(last_stop.parse::<LastStop>().expect("a last stop"));
    }
    if let Some(store) = flags.get("--identity-store") {
        config = config.with_identity_store(store.parse::<IdentityStoreChoice>().expect("a store"));
    }
    let mut timings = ServerTimings::default();
    if let Some(handoff) = flags.get("--election-handoff-ms") {
        timings.election_handoff = Duration::from_millis(handoff.parse().expect("milliseconds"));
    }
    // A Server the test failed to stop ends soon after the test's directory is gone.
    let timings = timings.with_state_dir_check_interval(Duration::from_millis(100));
    let served = runtime().block_on(async move {
        let signals = ShutdownSignals::listen()?;
        server::spawn_with_provider_and_timings(config, Arc::new(Inert), timings)
            .await?
            .run_until_signalled(signals)
            .await
    });
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:?}");
            ExitCode::FAILURE
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// A Provider that offers no Model and starts no Session, which is all a Server needs to serve.
struct Inert;

impl ProviderRuntime for Inert {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new("none")
    }

    fn display_name(&self) -> &str {
        "none"
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async { Err(ProviderError::new("No Model is offered.")) })
    }

    fn start_session(
        &self,
        _request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        Box::pin(async { Err(ProviderError::new("No Session starts on this test Server.")) })
    }

    fn run_errand(&self, _errand: ProviderErrand) -> ErrandFuture<'_> {
        Box::pin(async { Err(ProviderError::new("No errand runs on this test Server.").into()) })
    }

    fn errand_selection(&self) -> Option<AgentSelection> {
        None
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// A Channel of the test's own under a state directory of its own, and its Config Documents' root.
struct Channel {
    name: &'static str,
    state: tempfile::TempDir,
    config_root: tempfile::TempDir,
}

impl Channel {
    fn new(name: &'static str) -> Channel {
        Channel {
            name,
            state: tempfile::tempdir().expect("a state directory"),
            config_root: tempfile::tempdir().expect("a config root"),
        }
    }

    fn server_config(&self) -> ServerConfig {
        ServerConfig::new(self.state.path(), self.name)
            .expect("a Channel")
            .with_config_dir(self.config_root.path())
    }

    /// The configuration the app's start reaches this Channel with.
    fn client_config(&self) -> ManagedClientConfig {
        ManagedClientConfig::new(self.state.path(), self.name)
            .expect("a Channel")
            .with_config_dir(self.config_root.path())
            .with_startup_timeout(PROGRESS_DEADLINE)
    }
}

/// A Server this test caused to be launched, stopped as the test ends however it ends.
struct Launched(ManagedClientConfig);

impl Drop for Launched {
    fn drop(&mut self) {
        let stopped = runtime().block_on(stop_server(&self.0));
        if !std::thread::panicking() {
            assert!(
                matches!(stopped, Ok(ServerStop::Stopped(_))),
                "the Server started was not running: {stopped:?}"
            );
        }
    }
}

/// The process's start on `config`, carrying this executable, and what it lands but for what the run hands a window
/// once attached, which it answers as a window with nothing open would, asking nothing.
struct Started {
    _start: ServerStart,
    requests: StartRequests,
    events: mpsc::Receiver<StartEvent>,
}

impl Started {
    fn on(config: ManagedClientConfig) -> Started {
        let carried = std::env::current_exe().expect("this executable");
        let (requests, received) = StartRequests::channel();
        let (landed, events) = mpsc::channel();
        let landed = std::sync::Mutex::new(landed);
        let replier = std::sync::Mutex::new(None::<Replier>);
        let start = ServerStart::spawn(
            Ok(StartConfig::new(config, carried)),
            received,
            Arc::new(move |event| match event {
                StartEvent::Running(route) => *replier.lock().unwrap() = Some(route),
                StartEvent::Handed(handed) => {
                    let mut replier = replier.lock().unwrap();
                    let replier = replier
                        .as_mut()
                        .expect("the run began before it handed anything");
                    if let Some((ticket, _)) = replier.take(*handed, Whereabouts::default()) {
                        replier.send(Reply::answering(ticket, Whereabouts::default(), []));
                    }
                }
                event => {
                    let _ = landed.lock().unwrap().send(event);
                }
            }),
        )
        .expect("the start's thread");
        Started {
            _start: start,
            requests,
            events,
        }
    }

    fn next(&self) -> StartEvent {
        self.events
            .recv_timeout(PROGRESS_DEADLINE)
            .expect("the start says something in time")
    }

    /// The stages reported until the Server answered and its Settings arrived, and what it answered.
    fn until_attached(&self) -> (Vec<ConnectStage>, Health) {
        let mut stages = Vec::new();
        let mut answered = None;
        loop {
            match self.next() {
                StartEvent::Stage(stage) => stages.push(stage),
                StartEvent::Failed(failure) => panic!("the start failed: {failure:#?}"),
                ended @ (StartEvent::Stopped | StartEvent::AnotherRelease(_)) => {
                    panic!("the start ended: {ended:?}")
                }
                StartEvent::Server(event) => match *event {
                    ManagedEvent::Connected(health) => answered = Some(health),
                    ManagedEvent::SettingsSnapshot(_) => {
                        let health = answered.expect("the Server answered before its Settings");
                        return (stages, health);
                    }
                    _ => {}
                },
                StartEvent::Running(_) | StartEvent::Handed(_) => {
                    unreachable!("answered as it lands")
                }
            }
        }
    }

    /// The stages reported until the start failed, and the failure.
    fn until_failed(&self) -> (Vec<ConnectStage>, shaman_desktop::start::StartFailure) {
        let mut stages = Vec::new();
        loop {
            match self.next() {
                StartEvent::Stage(stage) => stages.push(stage),
                StartEvent::Failed(failure) => return (stages, failure),
                StartEvent::Server(event) => panic!("the start attached: {event:?}"),
                ended @ (StartEvent::Stopped | StartEvent::AnotherRelease(_)) => {
                    panic!("the start ended: {ended:?}")
                }
                StartEvent::Running(_) | StartEvent::Handed(_) => {
                    unreachable!("answered as it lands")
                }
            }
        }
    }
}

fn attaches_to_a_server_of_its_own_build_without_replacing_it() {
    let runtime = runtime();
    let channel = Channel::new("desktop-test-attaches");
    let server = runtime
        .block_on(server::spawn_with_provider_and_timings(
            channel.server_config(),
            Arc::new(Inert),
            ServerTimings::default(),
        ))
        .expect("a Server in this process");
    let running = server.descriptor().identity.instance_id;

    let started = Started::on(channel.client_config());
    let (stages, health) = started.until_attached();

    assert_eq!(stages, [ConnectStage::Finding, ConnectStage::Attaching]);
    assert_eq!(
        health.identity.instance_id, running,
        "the app attached to the Server already running, of the same build, and replaced it not"
    );
    assert_eq!(health.identity.pid, std::process::id());
    runtime
        .block_on(server.shutdown())
        .expect("the Server stops");
}

fn starts_the_carried_shaman_where_no_server_is_ready() {
    let channel = Channel::new("desktop-test-starts");
    let started = Started::on(channel.client_config());
    let _launched = Launched(channel.client_config());

    let (stages, health) = started.until_attached();

    assert_eq!(
        stages,
        [
            ConnectStage::Finding,
            ConnectStage::Starting,
            ConnectStage::Attaching
        ]
    );
    assert_ne!(
        health.identity.pid,
        std::process::id(),
        "the Server attached to runs in a process the start launched"
    );
    assert_eq!(
        health.identity.build_identity,
        shaman::build_identity::for_current_executable().unwrap(),
        "the Server launched is the shaman the app carries"
    );
}

fn a_carried_shaman_that_exits_fails_the_start_with_its_log_until_asked_again() {
    let channel = Channel::new("desktop-test-exits");
    let started = Started::on(channel.client_config().with_server_env(EXIT_VARIABLE, "1"));

    let (stages, failure) = started.until_failed();

    assert_eq!(stages, [ConnectStage::Finding, ConnectStage::Starting]);
    assert_eq!(failure.cause, Cause::Startup(StartupFailure::Exited));
    assert_eq!(
        failure.log.as_deref(),
        Some(log_of(&channel).as_path()),
        "{failure:#?}"
    );
    let tail = failure
        .log_tail
        .expect("the log holds what the Server said");
    assert!(tail.contains(EXIT_MESSAGE), "{tail}");

    // Nothing retries by itself: only a request starts again.
    started.requests.ask(StartRequest::Start);
    let (stages, failure) = started.until_failed();
    assert_eq!(stages, [ConnectStage::Finding, ConnectStage::Starting]);
    assert_eq!(failure.cause, Cause::Startup(StartupFailure::Exited));
}

fn a_manual_stop_stands_stopped_until_start_server_launches_another() {
    let channel = Channel::new("desktop-test-stopped");
    let started = Started::on(channel.client_config());
    let _launched = Launched(channel.client_config());
    let (_, first) = started.until_attached();

    let stopped = runtime().block_on(stop_server(&channel.client_config()));
    assert!(
        matches!(stopped, Ok(ServerStop::Stopped(_))),
        "the Server the app started was running: {stopped:?}"
    );
    loop {
        match started.next() {
            StartEvent::Stopped => break,
            StartEvent::Server(_) => {}
            other => panic!("the start did not end as stopped: {other:?}"),
        }
    }
    // Read once, with no wait: nothing has followed the stop, and the Channel has no Server serving. That nothing
    // starts one later by itself is held by `start`'s own tests, which see the client let go of.
    let after = started.events.try_recv();
    assert!(
        after.is_err(),
        "the start went on after the stop: {after:?}"
    );
    let status = runtime().block_on(server_status(&channel.client_config()));
    assert!(
        !matches!(
            status,
            Ok(ServerStatus::Ready(_) | ServerStatus::Starting(_))
        ),
        "a Server serves the Channel after its stop: {status:?}"
    );

    // "Start server" is a launch made after the stop, which the stop does not hold back.
    started.requests.ask(StartRequest::Start);
    let (stages, second) = started.until_attached();
    assert_eq!(
        stages,
        [
            ConnectStage::Finding,
            ConnectStage::Starting,
            ConnectStage::Attaching
        ]
    );
    assert_ne!(
        second.identity.instance_id, first.identity.instance_id,
        "a Server of its own was launched"
    );
}

fn log_of(channel: &Channel) -> PathBuf {
    Path::new(channel.state.path())
        .join(channel.name)
        .join("server.log")
}

/// The app's window closing ends `App::run`, and `main` returns, letting go of the start, its run and its client, and
/// the process ends. The Server it launched is a process of its own, which goes on serving.
fn a_start_let_go_of_as_its_window_closes_leaves_the_server_it_launched_running() {
    let channel = Channel::new("desktop-test-closes");
    let started = Started::on(channel.client_config());
    let _launched = Launched(channel.client_config());
    let (_, attached) = started.until_attached();

    let Started {
        _start,
        requests,
        events,
    } = started;
    drop(_start);
    drop(requests);
    // The start ends once nothing is left to ask it for a start, which lets go of its client with it: what it says
    // meanwhile is passed over, and it says nothing more once it has ended.
    loop {
        match events.recv_timeout(PROGRESS_DEADLINE) {
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the start did not end with its window"),
        }
    }
    let status = runtime().block_on(server_status(&channel.client_config()));
    assert!(
        matches!(
            &status,
            Ok(ServerStatus::Ready(health))
                if health.identity.instance_id == attached.identity.instance_id
        ),
        "the Server the app started serves on after it: {status:?}"
    );
}
