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
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use shaman::{
    IdentityStoreChoice, LastStop,
    managed_client::{
        ConnectStage, KeeperTimings, ManagedClient, ManagedClientConfig, ManagedEvent,
        RestartStage, ServerStatus, ServerStop, StartupFailure, keep_server, server_status,
        stop_server,
    },
    protocol::{
        AgentId, AgentIdentity, AgentSelection, ApprovalId, ApprovalPosture, CreateSessionRequest,
        Decision, ExecutionDirectory, Health, InitialPrompt, MessageRole, ModelId, PromptId,
        ProviderId, QuestionnaireId, QuestionnaireSubmission, SessionReference, SkillCatalog,
        Workspace,
    },
    provider::{
        AttributedProviderEvent, ErrandFuture, ProviderDecisionDelivery, ProviderErrand,
        ProviderError, ProviderEvent, ProviderEventStream, ProviderFuture, ProviderInterruption,
        ProviderModelDiscovery, ProviderPostureApplication, ProviderQuestionnaireDelivery,
        ProviderRuntime, ProviderSession, ProviderSessionConnection, ProviderSessionRequest,
        ProviderSteerInput, ProviderSubagentId, ProviderTurnInput,
    },
    server::{self, ServerConfig, ServerTimings, ShutdownSignals},
};
use shaman_client_model::{
    client::ClientModel,
    entrance::{ClientEvent, ReaderAct},
    notice::SERVER_RESTARTED,
};
use shaman_client_runtime::{
    Event, Reply, RuntimeEvent, RuntimeTimings, Wants, Whereabouts, owed, taking,
};
use shaman_desktop::run::{Ask, Desktop, Replier};
use shaman_desktop::start::{
    Cause, ServerStart, StartConfig, StartEvent, StartRequest, StartRequests,
};

#[path = "support/release.rs"]
mod release;
#[path = "server/updates.rs"]
mod updates;
#[path = "server/wsl.rs"]
mod wsl;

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

/// Set in a launched Server's environment on Unix, writes its NUL-delimited `KEY=VALUE` environment
/// to that path before serving so tests can inspect what the launched Server inherited.
const DUMP_ENV_VARIABLE: &str = "SHAMAN_DESKTOP_TEST_DUMP_ENV";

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
    (
        "killing_the_server_under_an_open_session_recovers_and_stays_in_it",
        killing_the_server_under_an_open_session_recovers_and_stays_in_it,
    ),
    (
        "a_failed_recovery_attempt_reports_its_error_and_keeps_retrying",
        a_failed_recovery_attempt_reports_its_error_and_keeps_retrying,
    ),
    #[cfg(unix)]
    (
        "attaching_to_a_running_server_does_not_read_the_shell_environment",
        attaching_to_a_running_server_does_not_read_the_shell_environment,
    ),
    #[cfg(unix)]
    (
        "starting_a_server_overlays_shell_env_keeps_unset_app_vars_and_reads_afresh_on_second_start",
        starting_a_server_overlays_shell_env_keeps_unset_app_vars_and_reads_afresh_on_second_start,
    ),
    #[cfg(unix)]
    (
        "startup_timeout_counts_from_after_the_shell_environment_read",
        startup_timeout_counts_from_after_the_shell_environment_read,
    ),
    (
        "restarting_the_server_replaces_it_so_an_attached_tui_follows_and_a_keeper_starts_none",
        restarting_the_server_replaces_it_so_an_attached_tui_follows_and_a_keeper_starts_none,
    ),
    #[cfg(unix)]
    (
        "a_manual_stop_during_restart_shell_read_does_not_wedge_a_subsequent_start_server",
        a_manual_stop_during_restart_shell_read_does_not_wedge_a_subsequent_start_server,
    ),
    (
        "an_apply_the_app_asks_for_is_handed_to_its_helper_as_the_platform_spawns_it",
        updates::an_apply_the_app_asks_for_is_handed_to_its_helper_as_the_platform_spawns_it,
    ),
    (
        "wsl_discovery_streams_live_snapshots_and_refresh_updates_distros",
        wsl::wsl_discovery_streams_live_snapshots_and_refresh_updates_distros,
    ),
    (
        "wsl_setup_streams_identity_consent_and_handles_cancel_end_to_end",
        wsl::wsl_setup_streams_identity_consent_and_handles_cancel_end_to_end,
    ),
];

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.split_first() {
        Some((first, rest)) if first == "__server" => serve(rest),
        Some((first, rest)) if first == "__apply-update" => updates::stand_in_helper(rest),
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
    if let Some(dump_path) = std::env::var_os(DUMP_ENV_VARIABLE) {
        let mut bytes = Vec::new();
        for (key, value) in std::env::vars_os() {
            bytes.extend_from_slice(key.as_encoded_bytes());
            bytes.push(b'=');
            bytes.extend_from_slice(value.as_encoded_bytes());
            bytes.push(0);
        }
        std::fs::write(dump_path, bytes).expect("write dumped server environment");
    }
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
    // It stands in the OS's temporary directory rather than the one it was launched in, which is
    // the developer's checkout: the app's Landing, given no base, is resolved there.
    let mut config = ServerConfig::new(required("--state-dir"), required("--channel"))
        .expect("the launcher names a Channel")
        .with_data_dir(required("--data-dir"))
        .with_current_dir(std::env::temp_dir())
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
    let mut timings = ServerTimings::default().without_scheduled_worktree_reclaim();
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

/// A Provider that accepts Sessions with no model output, so real Server processes can persist and reopen Sessions.
struct Inert;

impl ProviderRuntime for Inert {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new("none")
    }

    fn display_name(&self) -> &str {
        "none"
    }

    fn source(&self) -> shaman::protocol::ProviderSource {
        shaman::protocol::ProviderSource::Manual
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async { Err(ProviderError::new("No Model is offered.")) })
    }

    fn skill_catalog(&self, _workspace: &Path) -> ProviderFuture<'_, SkillCatalog> {
        Box::pin(async { Err(ProviderError::new("No Skills are offered.")) })
    }

    fn start_session(
        &self,
        _request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        Box::pin(async {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<
                Result<AttributedProviderEvent, ProviderError>,
            >();
            let events: ProviderEventStream =
                Box::pin(futures_util::stream::unfold(rx, |mut rx| async {
                    rx.recv().await.map(|event| (event, rx))
                }));
            Ok(ProviderSessionConnection::new(
                AgentIdentity {
                    agent: AgentId::new("inert"),
                    selection: AgentSelection {
                        provider: ProviderId::new("none"),
                        model: ModelId::new("inert"),
                        options: Vec::new(),
                    },
                },
                None,
                Arc::new(InertSession { events: tx }),
                events,
            ))
        })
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

struct InertSession {
    events: tokio::sync::mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
}

impl ProviderSession for InertSession {
    fn update_approval_posture(
        &self,
        _posture: ApprovalPosture,
        _has_active_work: bool,
    ) -> ProviderFuture<'_, ProviderPostureApplication> {
        Box::pin(async { Ok(ProviderPostureApplication::NextTurn) })
    }

    fn submit_decision(
        &self,
        _id: ApprovalId,
        _decision: Decision,
    ) -> ProviderFuture<'_, ProviderDecisionDelivery> {
        Box::pin(async { Ok(ProviderDecisionDelivery::complete()) })
    }

    fn submit_questionnaire(
        &self,
        _id: QuestionnaireId,
        _submission: QuestionnaireSubmission,
    ) -> ProviderFuture<'_, ProviderQuestionnaireDelivery> {
        Box::pin(async { Ok(ProviderQuestionnaireDelivery::complete()) })
    }

    fn start_turn(&self, _input: ProviderTurnInput) -> ProviderFuture<'_, ()> {
        for event in [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Ready.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ] {
            let _ = self.events.send(Ok(event.into()));
        }
        Box::pin(async { Ok(()) })
    }

    fn steer_turn(&self, _input: ProviderSteerInput) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption> {
        Box::pin(async { Ok(ProviderInterruption::Stopped) })
    }

    fn stop_subagents(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn stop_subagent(&self, _subagent_id: ProviderSubagentId) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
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

    /// The configuration of a Server of this Channel in this process, standing in the OS's temporary directory
    /// rather than this process's, which is the developer's checkout.
    fn server_config(&self) -> ServerConfig {
        ServerConfig::new(self.state.path(), self.name)
            .expect("a Channel")
            .with_config_dir(self.config_root.path())
            .with_current_dir(std::env::temp_dir())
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

/// What the start lands, as this test reads it: what it says of itself, and what the Server says through its run.
#[derive(Debug)]
enum Said {
    Start(StartEvent),
    Server(Box<ManagedEvent>),
}

/// The process's start on `config`, carrying this executable, and what it lands. What its run hands a window it answers
/// as a window with nothing open would, asking nothing, and passes on what the Server said of its own life.
struct Started {
    _start: ServerStart,
    requests: StartRequests,
    events: mpsc::Receiver<Said>,
}

impl Started {
    fn on(config: ManagedClientConfig) -> Started {
        let carried = std::env::current_exe().expect("this executable");
        Started::with_start_config(StartConfig::new(config, carried))
    }

    fn with_start_config(start_config: StartConfig) -> Started {
        let (requests, received) = StartRequests::channel();
        let (landed, events) = mpsc::channel();
        let landed = std::sync::Mutex::new(landed);
        let replier = std::sync::Mutex::new(None::<Replier>);
        let start = ServerStart::spawn(
            Ok(start_config),
            received,
            Arc::new(move |event| match event {
                StartEvent::Running(route) => *replier.lock().unwrap() = Some(route),
                StartEvent::ServerLog(_) => {}
                StartEvent::Handed(handed) => {
                    let mut replier = replier.lock().unwrap();
                    let replier = replier
                        .as_mut()
                        .expect("the run began before it handed anything");
                    if let Some((ticket, event)) = replier.take(*handed, Whereabouts::default()) {
                        replier.send(Reply::answering(ticket, Whereabouts::default(), []));
                        if let Event::Runtime(RuntimeEvent::Lifecycle(event)) = event {
                            let _ = landed.lock().unwrap().send(Said::Server(Box::new(event)));
                        }
                    }
                }
                event => {
                    let _ = landed.lock().unwrap().send(Said::Start(event));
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

    fn next(&self) -> Said {
        self.events
            .recv_timeout(PROGRESS_DEADLINE)
            .expect("the start says something in time")
    }

    /// The stages reported until the Server answered and its Settings arrived, and what it answered.
    fn until_attached(&self) -> (Vec<ConnectStage>, Health) {
        let (stages, health, _) = self.until_attached_with_shell_env();
        (stages, health)
    }

    /// Like [`Self::until_attached`], also returning any shell-environment outcomes reported during
    /// the start.
    fn until_attached_with_shell_env(
        &self,
    ) -> (
        Vec<ConnectStage>,
        Health,
        Vec<shaman_desktop::shell_env::ShellEnvOutcome>,
    ) {
        let mut stages = Vec::new();
        let mut outcomes = Vec::new();
        let mut answered = None;
        loop {
            match self.next() {
                Said::Start(StartEvent::Stage(stage)) => stages.push(stage),
                Said::Start(StartEvent::ShellEnvironment(outcome)) => outcomes.push(outcome),
                Said::Server(event) => match *event {
                    ManagedEvent::Connected(health) => answered = Some(health),
                    ManagedEvent::SettingsSnapshot(_) => {
                        let health = answered.expect("the Server answered before its Settings");
                        return (stages, health, outcomes);
                    }
                    _ => {}
                },
                ended @ Said::Start(_) => panic!("the start failed or ended: {ended:?}"),
            }
        }
    }

    /// The stages reported until the start failed, and the failure.
    fn until_failed(&self) -> (Vec<ConnectStage>, shaman_desktop::start::StartFailure) {
        let mut stages = Vec::new();
        loop {
            match self.next() {
                Said::Start(StartEvent::Stage(stage)) => stages.push(stage),
                Said::Start(StartEvent::Failed(failure)) => return (stages, failure),
                other => panic!("the start attached or ended: {other:?}"),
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
            ServerTimings::default().without_scheduled_worktree_reclaim(),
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
            Said::Start(StartEvent::Stopped) => break,
            Said::Server(_) => {}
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

/// A real Server OS process (`current_exe() __server`) owned by the test, killed on drop if still running.
struct SpawnedServer {
    child: Option<Child>,
    pid: u32,
}

impl SpawnedServer {
    fn spawn(channel: &Channel) -> Self {
        let runtime_dir = channel.state.path().join(channel.name);
        std::fs::create_dir_all(&runtime_dir).expect("create Channel runtime directory");
        let carried = std::env::current_exe().expect("this executable");
        let child = Command::new(carried)
            .arg("__server")
            .arg("--state-dir")
            .arg(channel.state.path())
            .arg("--data-dir")
            .arg(channel.state.path())
            .arg("--channel")
            .arg(channel.name)
            .arg("--config-dir")
            .arg(channel.config_root.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn a real Server process");
        let pid = child.id();
        Self {
            child: Some(child),
            pid,
        }
    }

    fn wait_ready(&mut self, config: &ManagedClientConfig) -> Health {
        let rt = runtime();
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            if let Some(child) = self.child.as_mut()
                && let Some(status) = child.try_wait().expect("inspect spawned Server")
            {
                panic!("spawned Server exited early: {status}");
            }
            if let Ok(ServerStatus::Ready(health)) = rt.block_on(server_status(config)) {
                return health;
            }
            assert!(
                Instant::now() < deadline,
                "spawned Server did not become ready in time"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Drives a real [`ClientModel`] against a [`ServerStart`] over real Server processes, mirroring `Window`'s reply loop.
struct DrivenModel {
    _start: ServerStart,
    requests: StartRequests,
    events: mpsc::Receiver<StartEvent>,
    replier: Option<Replier>,
    model: ClientModel,
    snapshots_received: usize,
    connected_healths: Vec<Health>,
    restart_stages: Vec<RestartStage>,
    shell_env_outcomes: Vec<shaman_desktop::shell_env::ShellEnvOutcome>,
    trace: Vec<String>,
}

impl DrivenModel {
    fn on(config: ManagedClientConfig, home: PathBuf) -> Self {
        let carried = std::env::current_exe().expect("this executable");
        let start_config = StartConfig::new(config, carried);
        Self::with_start_config(start_config, home)
    }

    fn with_start_config(start_config: StartConfig, home: PathBuf) -> Self {
        let (requests, received) = StartRequests::channel();
        let (tx, events) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let start_config = start_config.with_runtime_timings(RuntimeTimings {
            reconnect_grace: Duration::from_millis(5),
            unreachable_after: Duration::from_millis(15),
            tick: Duration::from_millis(5),
            ..RuntimeTimings::default()
        });
        let start = ServerStart::spawn(
            Ok(start_config),
            received,
            Arc::new(move |event| {
                let _ = tx.lock().unwrap().send(event);
            }),
        )
        .expect("the start's thread");
        Self {
            _start: start,
            requests,
            events,
            replier: None,
            model: ClientModel::new(Workspace::directory(home)),
            snapshots_received: 0,
            connected_healths: Vec::new(),
            restart_stages: Vec::new(),
            shell_env_outcomes: Vec::new(),
            trace: Vec::new(),
        }
    }

    fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            landing_origin: self.model.landing_origin().clone(),
            session: self.model.open().reference().cloned(),
            held_posture: self.model.held_posture().cloned(),
        }
    }

    fn wants(&self) -> Wants {
        Wants {
            awaiting_reconnecting: self.model.connection().origins_awaiting_reconnecting(),
            awaiting_grace: self.model.connection().origins_awaiting_grace(),
            opening_loading: self.model.open().loading_deadline(),
            ticking: self.model.owes_live_output_growth(),
            ..Wants::default()
        }
    }

    /// What the model asks of this machine's Server's updater, as the window asks it on every reply once attached.
    fn update_asks(&mut self) -> Vec<Ask> {
        let presentable = self.model.settings_received();
        owed::update_asks(&mut self.model, presentable)
    }

    /// What the model asks of this machine's Server for WSL2 management.
    fn wsl_asks(&mut self) -> Vec<Ask> {
        self.model
            .wsl_mut()
            .take_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(shaman_client_runtime::RuntimeRequest::Wsl(ask)))
            .collect()
    }

    fn reply(&mut self, mut asks: Vec<Ask>) {
        asks.extend(self.update_asks());
        asks.extend(self.wsl_asks());
        let reply = Reply::asking(self.whereabouts(), asks).wanting(self.wants());
        if let Some(replier) = self.replier.as_mut() {
            replier.send(reply);
        }
    }

    fn open_session(&mut self, reference: SessionReference) {
        let applied = self
            .model
            .apply(ClientEvent::Reader(ReaderAct::OpenSession(
                reference.clone(),
                Instant::now(),
            )))
            .unwrap_or_default();
        let mut asks = owed::owed::<Desktop>(applied);
        asks.push(owed::opening(reference));
        self.reply(asks);
    }

    fn pump_one(&mut self, deadline: Instant) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let event = self
            .events
            .recv_timeout(remaining.min(Duration::from_millis(50)));
        let Ok(event) = event else {
            return;
        };
        match event {
            StartEvent::Running(replier) => {
                self.replier = Some(replier);
                self.reply(Vec::new());
            }
            StartEvent::Handed(handed) => {
                let whereabouts = self.whereabouts();
                let Some(replier) = self.replier.as_mut() else {
                    return;
                };
                let Some((ticket, event)) = replier.take(*handed, whereabouts) else {
                    return;
                };
                let mut asks = self.take(event);
                asks.extend(self.update_asks());
                asks.extend(self.wsl_asks());
                let reply =
                    Reply::answering(ticket, self.whereabouts(), asks).wanting(self.wants());
                if let Some(replier) = self.replier.as_mut() {
                    replier.send(reply);
                }
            }
            StartEvent::Stage(_) | StartEvent::ServerLog(_) => {}
            StartEvent::ShellEnvironment(outcome) => {
                self.shell_env_outcomes.push(outcome);
            }
            StartEvent::RestartStage(stage) => {
                self.restart_stages.push(stage);
                if stage == RestartStage::Stopping {
                    self.model.note_new_instance_asked();
                }
            }
            other => panic!("unexpected start event during recovery test: {other:?}"),
        }
    }

    fn take(&mut self, event: Event<Desktop>) -> Vec<Ask> {
        let Event::Runtime(event) = event else {
            return Vec::new();
        };
        if let RuntimeEvent::Update(answer) = event {
            self.trace.push(format!("Update({answer:?})"));
            self.model.hear_update_answer(answer);
            return Vec::new();
        }
        if let RuntimeEvent::Wsl(answer) = event {
            self.trace.push(format!("Wsl({answer:?})"));
            self.model.wsl_mut().take_answer(answer);
            return Vec::new();
        }
        let label = match &event {
            RuntimeEvent::Lifecycle(e) => format!("Lifecycle({e:?})"),
            RuntimeEvent::Session(shaman_client::SessionEvent::Snapshot(_)) => {
                self.snapshots_received += 1;
                "Session(Snapshot)".to_owned()
            }
            RuntimeEvent::Session(_) => "Session(other)".to_owned(),
            RuntimeEvent::SessionAttached { .. } => {
                self.snapshots_received += 1;
                "SessionAttached".to_owned()
            }
            RuntimeEvent::SessionAttachFailed { failure, .. } => {
                format!("SessionAttachFailed({failure:?})")
            }
            RuntimeEvent::SessionStreamEnded => "SessionStreamEnded".to_owned(),
            RuntimeEvent::ReconnectingElapsed(o) => format!("ReconnectingElapsed({o:?})"),
            RuntimeEvent::GraceElapsed(o) => format!("GraceElapsed({o:?})"),
            other => format!("Other({:?})", std::mem::discriminant(other)),
        };
        if let RuntimeEvent::Lifecycle(ManagedEvent::Connected(health)) = &event {
            self.connected_healths.push(health.clone());
        }
        if matches!(event, RuntimeEvent::SessionStreamEnded) {
            let asks: Vec<Ask> = owed::after_stream_ended(&self.whereabouts())
                .into_iter()
                .collect();
            self.trace.push(format!("{label} -> asks={}", asks.len()));
            return asks;
        }
        let is_lifecycle = matches!(event, RuntimeEvent::Lifecycle(_));
        let Ok(model_event) = taking::model_event(event, Instant::now()) else {
            self.trace.push(format!("{label} -> ignored"));
            return Vec::new();
        };
        let applied = self.model.apply(model_event).unwrap_or_default();
        let reattach = applied.reattach.is_some();
        let ended = applied.ended.is_some();
        let mut asks = owed::owed(applied);
        if is_lifecycle {
            asks.extend(owed::after_lifecycle(&self.whereabouts()));
        }
        self.trace.push(format!(
            "{label} -> reattach={reattach} ended={ended} asks={} open={:?}",
            asks.len(),
            self.model.open().reference().map(|r| r.session_id)
        ));
        asks
    }

    fn until(&mut self, what: &str, mut predicate: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        while !predicate(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting until {what}; snapshots={}, open={:?}, error={:?}, trace={:#?}",
                self.snapshots_received,
                self.model.open().reference(),
                self.model.open().opening_error(),
                self.trace
            );
            self.pump_one(deadline);
        }
    }
}

/// Real OS Server process #1 is killed abruptly under an open Session with a draft: the client presents loss after
/// grace, launches real OS Server process #2, reattaches, reopens the Session afresh with its draft intact, and raises
/// the restart Notice.
fn killing_the_server_under_an_open_session_recovers_and_stays_in_it() {
    let channel = Channel::new("desktop-test-kill-recovers");
    let config = channel
        .client_config()
        .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(50));
    let mut server1 = SpawnedServer::spawn(&channel);
    let first_health = server1.wait_ready(&config);
    assert_eq!(first_health.identity.pid, server1.pid);

    let workspace_holder = tempfile::tempdir().expect("a workspace directory");
    let workspace = workspace_holder.path().join("project");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let mut driven = DrivenModel::on(config.clone(), workspace.clone());
    // Stops whichever Server #2 is launched during recovery when the test exits.
    let _launched = Launched(config.clone());

    driven.until("initial Server answers", |d| {
        !d.connected_healths.is_empty() && d.model.settings_received()
    });
    assert_eq!(driven.connected_healths[0].identity.pid, server1.pid);

    // Create a real persisted Session on Server #1 and open it in the model.
    let session_id = runtime().block_on(async {
        let client = ManagedClient::connect(config.clone())
            .await
            .expect("attach test client to Server #1");
        client
            .create_session(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.clone(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Survive a killed server".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .await
            .expect("create Session on Server #1")
            .session
            .id
    });
    let reference = SessionReference::new(Default::default(), session_id);
    driven.open_session(reference.clone());
    driven.until(
        "open Session hydrates and completes its initial turn on Server #1",
        |d| {
            d.snapshots_received >= 1
                && d.model.open().snapshot().is_some_and(|s| {
                    s.session.id == session_id
                        && s.turns
                            .last()
                            .is_some_and(|t| t.status == shaman::protocol::TurnStatus::Completed)
                        && s.messages
                            .iter()
                            .any(|m| m.role == MessageRole::Agent && m.content == "Ready.")
                })
        },
    );
    let snapshots_before_kill = driven.snapshots_received;

    // Leave an unsent draft in the open Session.
    let draft_key = driven.model.draft_in_view();
    driven
        .model
        .drafts_mut()
        .draft_mut(draft_key.clone())
        .replace(0..0, "draft kept across server kill");

    // Kill Server #1 abruptly (real OS process termination, no graceful stop).
    server1.kill();

    // Loss is presented after the injected 5ms grace, then Server #2 launches and reattaches.
    driven.until("loss is presented after grace", |d| {
        d.model.connection().local_loss_presented()
    });
    driven.until("Server #2 attaches and clears loss", |d| {
        d.connected_healths.len() >= 2 && !d.model.connection().local_loss_presented()
    });
    let second_health = driven
        .connected_healths
        .last()
        .expect("second health recorded");
    assert_ne!(
        second_health.identity.instance_id, first_health.identity.instance_id,
        "recovery attached to a fresh Server instance"
    );
    assert_ne!(
        second_health.identity.pid, server1.pid,
        "recovery launched a fresh Server OS process"
    );

    // The reader is still in the open Session, hydrated afresh from Server #2, with their draft and the restart Notice.
    driven.until("open Session rehydrates afresh from Server #2", |d| {
        d.snapshots_received > snapshots_before_kill
            && d.model
                .open()
                .snapshot()
                .is_some_and(|s| s.session.id == session_id)
    });
    assert_eq!(driven.model.open().reference(), Some(&reference));
    assert_eq!(
        driven.model.drafts().text(&draft_key),
        "draft kept across server kill"
    );
    assert_eq!(
        driven
            .model
            .notices()
            .showing()
            .map(|notice| notice.text.as_str()),
        Some(SERVER_RESTARTED)
    );
}

/// When recovery tries to launch a replacement Server that exits before becoming ready, it reports the failure in one
/// sentence and keeps retrying on backoff.
fn a_failed_recovery_attempt_reports_its_error_and_keeps_retrying() {
    let channel = Channel::new("desktop-test-kill-fails-recovery");
    let plain_config = channel.client_config();
    let mut server1 = SpawnedServer::spawn(&channel);
    let _first = server1.wait_ready(&plain_config);

    // Attach to Server #1 already running, with EXIT_VARIABLE set for any subsequent launch attempt.
    let failing_config = plain_config
        .with_server_env(EXIT_VARIABLE, "1")
        .with_startup_timeout(Duration::from_millis(200))
        .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(20));
    let started = Started::on(failing_config);
    let _ = started.until_attached();

    // Kill Server #1 abruptly; recovery tries to launch Server #2, which exits immediately, and keeps retrying.
    server1.kill();

    let mut saw_failure = None;
    let mut max_attempt = 0u32;
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while saw_failure.is_none() || max_attempt < 2 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for failed recovery attempt and retry (saw_failure={saw_failure:?}, max_attempt={max_attempt})"
        );
        match started.next() {
            Said::Server(event) => match *event {
                ManagedEvent::Recovering(status) => {
                    max_attempt = max_attempt.max(status.attempt);
                }
                ManagedEvent::RecoveryAttemptFailed(failure) => {
                    saw_failure = Some(failure);
                }
                _ => {}
            },
            other => panic!("recovery should keep retrying, not end: {other:?}"),
        }
    }
    let failure = saw_failure.expect("a recovery failure was reported");
    assert!(
        matches!(
            failure,
            shaman::managed_client::RecoveryFailure::Exited
                | shaman::managed_client::RecoveryFailure::TimedOut
        ),
        "unexpected recovery failure: {failure:?}"
    );
}

#[cfg(unix)]
fn write_stand_in_shell(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

fn read_dumped_env(path: &Path) -> std::collections::HashMap<String, String> {
    let bytes = std::fs::read(path).expect("dumped env file exists");
    let mut map = std::collections::HashMap::new();
    for entry in bytes.split(|&b| b == 0) {
        if let Some(eq) = entry.iter().position(|&b| b == b'=') {
            let key = String::from_utf8_lossy(&entry[..eq]).into_owned();
            let val = String::from_utf8_lossy(&entry[eq + 1..]).into_owned();
            map.insert(key, val);
        }
    }
    map
}

/// Case 12 (ticket #783): Attaching to a Server already running does not run the shell reader.
#[cfg(unix)]
fn attaching_to_a_running_server_does_not_read_the_shell_environment() {
    let channel = Channel::new("desktop-test-shell-env-running");
    let config = channel.client_config();
    let mut existing = SpawnedServer::spawn(&channel);
    let _ready = existing.wait_ready(&config);

    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("shell-was-run");
    let shell = write_stand_in_shell(
        scratch.path(),
        "zsh",
        &format!("touch '{}'\nexit 1", marker.display()),
    );
    let shell_env = shaman_desktop::shell_env::ShellEnvConfig::system()
        .with_shell_env(Some(shell))
        .with_passwd_shell(None)
        .with_home_dir(Some(scratch.path().to_owned()))
        .with_is_terminal(false);
    let carried = std::env::current_exe().expect("this executable");
    let start_config = StartConfig::new(config, carried).with_shell_env(shell_env);

    let started = Started::with_start_config(start_config);
    let (stages, _health, outcomes) = started.until_attached_with_shell_env();
    assert_eq!(stages, [ConnectStage::Finding, ConnectStage::Attaching]);
    assert!(outcomes.is_empty());
    assert!(
        !marker.exists(),
        "attaching to an already-running Server must not invoke the shell"
    );
}

/// Cases 1, 13, 14, 15 (ticket #783): Starting a Server overlays the shell's environment, drops
/// SHLVL/PWD/OLDPWD/_/control vars, leaves variables omitted by the profile as the app had them,
/// and reads afresh on a second start in the same run.
#[cfg(unix)]
fn starting_a_server_overlays_shell_env_keeps_unset_app_vars_and_reads_afresh_on_second_start() {
    let channel = Channel::new("desktop-test-shell-env-start");
    let scratch = tempfile::tempdir().unwrap();
    let counter_file = scratch.path().join("count");
    let dump_file = scratch.path().join("dumped-env");
    let shell = write_stand_in_shell(
        scratch.path(),
        "zsh",
        &format!(
            r#"cmd=""
while [ $# -gt 0 ]; do
    if [ "$1" = "-c" ]; then shift; cmd="$1"; break; fi
    shift
done
mark=$(printf '%s' "$cmd" | sed 's/^printf \([^;]*\);.*/\1/')
n=0
if [ -f '{counter}' ]; then n=$(cat '{counter}'); fi
n=$((n + 1))
printf '%s' "$n" > '{counter}'
printf '%s' "$mark"
printf 'PATH=/stand-in/providers/bin:/usr/bin\0'
printf 'SHELL_GENERATION=run-%s\0' "$n"
printf 'SHLVL=99\0'
printf 'PWD=/fake/shell/pwd\0'
printf 'OLDPWD=/fake/shell/oldpwd\0'
printf '_=/usr/bin/env\0'
printf 'SHAMAN_RESOLVING_ENVIRONMENT=1\0'
printf 'DISABLE_AUTO_UPDATE=true\0'
printf '%s' "$mark"
"#,
            counter = counter_file.display()
        ),
    );
    let shell_env = shaman_desktop::shell_env::ShellEnvConfig::system()
        .with_shell_env(Some(shell))
        .with_passwd_shell(None)
        .with_home_dir(Some(scratch.path().to_owned()))
        .with_is_terminal(false);
    let client_config = channel
        .client_config()
        .with_server_env(DUMP_ENV_VARIABLE, &dump_file);
    let _stop = Launched(client_config.clone());
    let carried = std::env::current_exe().expect("this executable");
    let start_config = StartConfig::new(client_config.clone(), carried).with_shell_env(shell_env);

    // Start #1: no Server running -> shell is read and overlaid.
    let started = Started::with_start_config(start_config);
    let (stages, first_health, outcomes) = started.until_attached_with_shell_env();
    assert_eq!(
        stages,
        [
            ConnectStage::Finding,
            ConnectStage::ReadingEnvironment,
            ConnectStage::Starting,
            ConnectStage::Attaching,
        ]
    );
    assert_eq!(
        outcomes,
        [shaman_desktop::shell_env::ShellEnvOutcome::Clean]
    );
    let env1 = read_dumped_env(&dump_file);
    assert_eq!(
        env1.get("PATH").map(String::as_str),
        Some("/stand-in/providers/bin:/usr/bin")
    );
    assert_eq!(
        env1.get("SHELL_GENERATION").map(String::as_str),
        Some("run-1")
    );
    // Case 14: dropped names are not applied from the shell's output.
    assert!(!env1.contains_key("SHAMAN_RESOLVING_ENVIRONMENT"));
    assert!(!env1.contains_key("DISABLE_AUTO_UPDATE"));
    assert_ne!(env1.get("SHLVL").map(String::as_str), Some("99"));
    assert_ne!(env1.get("PWD").map(String::as_str), Some("/fake/shell/pwd"));
    assert_ne!(
        env1.get("OLDPWD").map(String::as_str),
        Some("/fake/shell/oldpwd")
    );
    // Case 15: a variable the profile omitted (HOME, present in the app) stays as the app had it.
    if let Ok(app_home) = std::env::var("HOME") {
        assert_eq!(env1.get("HOME"), Some(&app_home));
    }

    // Stop Server #1 manually and ask for a second start in the same run (Case 13).
    assert!(matches!(
        runtime().block_on(stop_server(&client_config)),
        Ok(ServerStop::Stopped(_))
    ));
    loop {
        if matches!(started.next(), Said::Start(StartEvent::Stopped)) {
            break;
        }
    }
    let _ = std::fs::remove_file(&dump_file);
    started.requests.ask(StartRequest::Start);
    let (stages2, second_health, outcomes2) = started.until_attached_with_shell_env();
    assert_ne!(
        second_health.identity.instance_id,
        first_health.identity.instance_id
    );
    assert_eq!(
        stages2,
        [
            ConnectStage::Finding,
            ConnectStage::ReadingEnvironment,
            ConnectStage::Starting,
            ConnectStage::Attaching,
        ]
    );
    assert_eq!(
        outcomes2,
        [shaman_desktop::shell_env::ShellEnvOutcome::Clean]
    );
    let env2 = read_dumped_env(&dump_file);
    assert_eq!(
        env2.get("SHELL_GENERATION").map(String::as_str),
        Some("run-2"),
        "second start in one run must read the shell environment afresh"
    );
    assert_eq!(std::fs::read_to_string(&counter_file).unwrap().trim(), "2");
}

/// The startup timeout counts from after the shell environment read completes, so a shell read
/// longer than the startup timeout still leaves the full startup timeout for the Server itself.
#[cfg(unix)]
fn startup_timeout_counts_from_after_the_shell_environment_read() {
    let channel = Channel::new("desktop-test-shell-env-timeout");
    let scratch = tempfile::tempdir().unwrap();
    // Stand-in shell takes 1.2s (> 1.0s startup_timeout) before answering cleanly.
    let shell = write_stand_in_shell(
        scratch.path(),
        "zsh",
        r#"cmd=""
while [ $# -gt 0 ]; do
    if [ "$1" = "-c" ]; then shift; cmd="$1"; break; fi
    shift
done
mark=$(printf '%s' "$cmd" | sed 's/^printf \([^;]*\);.*/\1/')
sleep 1.2
printf '%s' "$mark"
printf 'PATH=/after/slow/read/bin:/usr/bin\0'
printf '%s' "$mark"
"#,
    );
    let shell_env = shaman_desktop::shell_env::ShellEnvConfig::system()
        .with_shell_env(Some(shell))
        .with_passwd_shell(None)
        .with_home_dir(Some(scratch.path().to_owned()))
        .with_is_terminal(false)
        .with_interactive_timeout(Duration::from_secs(5));
    let client_config = channel
        .client_config()
        .with_startup_timeout(Duration::from_millis(1000));
    let _stop = Launched(client_config.clone());
    let carried = std::env::current_exe().expect("this executable");
    let start_config = StartConfig::new(client_config, carried).with_shell_env(shell_env);

    let started = Started::with_start_config(start_config);
    let (stages, _health, outcomes) = started.until_attached_with_shell_env();
    assert_eq!(
        stages,
        [
            ConnectStage::Finding,
            ConnectStage::ReadingEnvironment,
            ConnectStage::Starting,
            ConnectStage::Attaching,
        ]
    );
    assert_eq!(
        outcomes,
        [shaman_desktop::shell_env::ShellEnvOutcome::Clean]
    );
}

/// Real OS Server process #1 is running with an attached desktop app, an attached TUI Client,
/// and a running Keeper. Requesting a Restart from the desktop app:
/// - reads the shell's environment while Server #1 still serves (Unix),
/// - stops Server #1 as a Replacement (recording no Manual stop),
/// - launches real OS Server process #2 at once with the fresh environment,
/// - keeps the desktop app in its open Session with its draft and raises NO "server restarted"
///   notice,
/// - lets the attached TUI follow to Server #2 (not exiting) and DOES raise "server restarted",
/// - causes the running Keeper to start NONE of its own.
fn restarting_the_server_replaces_it_so_an_attached_tui_follows_and_a_keeper_starts_none() {
    let channel = Channel::new("desktop-test-restart-tui-keeper");
    let plain_config = channel
        .client_config()
        .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(50));
    let mut server1 = SpawnedServer::spawn(&channel);
    let first_health = server1.wait_ready(&plain_config);
    assert_eq!(first_health.identity.pid, server1.pid);

    let workspace_holder = tempfile::tempdir().expect("a workspace directory");
    let workspace = workspace_holder.path().join("project");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    // Stop whichever Server #2 is running when the test exits.
    let _launched = Launched(plain_config.clone());

    // Start a real Keeper watching this Channel. `no_longer_wanted` is only called if the Keeper
    // decides the Channel is unowned for two consecutive looks and tries to launch its own Server.
    let keeper_rt = runtime();
    let keeper_launches = Arc::new(AtomicUsize::new(0));
    let keeper_launches_for_task = Arc::clone(&keeper_launches);
    let keeper_config = plain_config
        .clone()
        .with_server_executable(std::env::current_exe().expect("this executable"))
        .with_server_env("SHAMAN_LAUNCHED_BY", "keeper");
    let keeper_task = keeper_rt.spawn(async move {
        let _ = keep_server(
            &keeper_config,
            KeeperTimings {
                look_interval: Duration::from_millis(250),
                max_launch_backoff: Duration::from_secs(2),
            },
            move || {
                keeper_launches_for_task.fetch_add(1, Ordering::SeqCst);
                false
            },
        )
        .await;
    });

    struct AbortKeeper(Option<tokio::task::JoinHandle<()>>);
    impl Drop for AbortKeeper {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let _keeper_guard = AbortKeeper(Some(keeper_task));

    // Configure the desktop app's start (with a stand-in shell on Unix that checks Server #1 is
    // still registered and serving during the shell read, and injects a fresh env marker).
    let carried = std::env::current_exe().expect("this executable");
    let scratch = tempfile::tempdir().unwrap();
    let dump_file = scratch.path().join("dumped-restart-env");
    #[cfg(unix)]
    let served_during_read_marker = scratch.path().join("old-server-still-registered");
    #[cfg(unix)]
    let desktop_start_config = {
        let descriptor_path = plain_config.runtime().descriptor_path();
        let shell = write_stand_in_shell(
            scratch.path(),
            "zsh",
            &format!(
                r#"cmd=""
while [ $# -gt 0 ]; do
    if [ "$1" = "-c" ]; then shift; cmd="$1"; break; fi
    shift
done
mark=$(printf '%s' "$cmd" | sed 's/^printf \([^;]*\);.*/\1/')
if [ -f '{descriptor}' ]; then
    touch '{marker}'
fi
printf '%s' "$mark"
printf 'PATH=/after/restart/providers/bin:/usr/bin\0'
printf 'SHELL_RESTART_MARKER=restarted-fresh\0'
printf '%s' "$mark"
"#,
                descriptor = descriptor_path.display(),
                marker = served_during_read_marker.display(),
            ),
        );
        let shell_env = shaman_desktop::shell_env::ShellEnvConfig::system()
            .with_shell_env(Some(shell))
            .with_passwd_shell(None)
            .with_home_dir(Some(scratch.path().to_owned()))
            .with_is_terminal(false);
        let client_config = plain_config
            .clone()
            .with_server_env(DUMP_ENV_VARIABLE, &dump_file)
            .with_server_env("SHAMAN_LAUNCHED_BY", "desktop");
        StartConfig::new(client_config, carried).with_shell_env(shell_env)
    };
    #[cfg(not(unix))]
    let desktop_start_config = {
        let client_config = plain_config
            .clone()
            .with_server_env(DUMP_ENV_VARIABLE, &dump_file)
            .with_server_env("SHAMAN_LAUNCHED_BY", "desktop");
        StartConfig::new(client_config, carried)
    };

    let mut desktop = DrivenModel::with_start_config(desktop_start_config, workspace.clone());
    // A second attached Client representing a TUI on the same Channel (no shell env source, never
    // calls `note_new_instance_asked`).
    let mut tui = DrivenModel::on(plain_config.clone(), workspace.clone());

    desktop.until("desktop attaches to Server #1", |d| {
        !d.connected_healths.is_empty() && d.model.settings_received()
    });
    tui.until("TUI attaches to Server #1", |t| {
        !t.connected_healths.is_empty() && t.model.settings_received()
    });
    assert_eq!(desktop.connected_healths[0].identity.pid, server1.pid);
    assert_eq!(tui.connected_healths[0].identity.pid, server1.pid);

    // Create a persisted Session on Server #1 and open it in both the desktop app and the TUI.
    let session_id = runtime().block_on(async {
        let client = ManagedClient::connect(plain_config.clone())
            .await
            .expect("attach test client to Server #1");
        client
            .create_session(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.clone(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Survive a server restart".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .await
            .expect("create Session on Server #1")
            .session
            .id
    });
    let reference = SessionReference::new(Default::default(), session_id);
    desktop.open_session(reference.clone());
    tui.open_session(reference.clone());
    desktop.until("desktop hydrates open Session on Server #1", |d| {
        d.snapshots_received >= 1
            && d.model
                .open()
                .snapshot()
                .is_some_and(|s| s.session.id == session_id)
    });
    tui.until("TUI hydrates open Session on Server #1", |t| {
        t.snapshots_received >= 1
            && t.model
                .open()
                .snapshot()
                .is_some_and(|s| s.session.id == session_id)
    });
    let desktop_snaps_before = desktop.snapshots_received;
    let tui_snaps_before = tui.snapshots_received;

    // Leave an unsent draft in the desktop app's composer.
    let draft_key = desktop.model.draft_in_view();
    desktop
        .model
        .drafts_mut()
        .draft_mut(draft_key.clone())
        .replace(0..0, "draft kept across restart");

    // Request Restart from the desktop app.
    desktop.requests.ask(StartRequest::Restart);

    // Wait for BOTH desktop and TUI to follow to Server #2 (pumping both in lockstep).
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while !(desktop.connected_healths.len() >= 2
        && desktop.snapshots_received > desktop_snaps_before
        && tui.connected_healths.len() >= 2
        && tui.snapshots_received > tui_snaps_before)
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Restart handoff; desktop_healths={}, tui_healths={}, desktop_stages={:?}, desktop_trace={:#?}, tui_trace={:#?}",
            desktop.connected_healths.len(),
            tui.connected_healths.len(),
            desktop.restart_stages,
            desktop.trace,
            tui.trace
        );
        desktop.pump_one(deadline);
        tui.pump_one(deadline);
    }

    let desktop_second = desktop.connected_healths.last().expect("desktop Server #2");
    let tui_second = tui.connected_healths.last().expect("TUI Server #2");
    assert_eq!(
        desktop_second.identity.instance_id, tui_second.identity.instance_id,
        "desktop and TUI followed to the same replacement Server"
    );
    assert_ne!(
        desktop_second.identity.instance_id, first_health.identity.instance_id,
        "Restart launched a fresh Server instance"
    );
    assert_ne!(
        desktop_second.identity.pid, server1.pid,
        "Restart launched a fresh Server OS process"
    );

    // No Manual stop was recorded for the Channel.
    assert_eq!(
        plain_config
            .runtime()
            .last_stop()
            .expect("read last stop")
            .stopped_instance(),
        None,
        "Restart is a replacement and records no Manual stop"
    );

    // Stages and shell environment checks.
    #[cfg(unix)]
    {
        assert_eq!(
            desktop.restart_stages,
            [
                RestartStage::ReadingEnvironment,
                RestartStage::Stopping,
                RestartStage::Launching,
            ]
        );
        assert_eq!(
            desktop.shell_env_outcomes,
            [shaman_desktop::shell_env::ShellEnvOutcome::Clean]
        );
        assert!(
            served_during_read_marker.exists(),
            "old Server was still registered and serving while the shell environment was read"
        );
        let env2 = read_dumped_env(&dump_file);
        assert_eq!(
            env2.get("SHELL_RESTART_MARKER").map(String::as_str),
            Some("restarted-fresh"),
            "Server #2 inherited the freshly read shell environment"
        );
    }
    #[cfg(not(unix))]
    {
        assert_eq!(
            desktop.restart_stages,
            [RestartStage::Stopping, RestartStage::Launching]
        );
        assert!(desktop.shell_env_outcomes.is_empty());
    }
    assert_eq!(
        read_dumped_env(&dump_file)
            .get("SHAMAN_LAUNCHED_BY")
            .map(String::as_str),
        Some("desktop"),
        "Server #2 was launched by the desktop app, not by the Keeper"
    );

    // Desktop stays in its open Session with its draft and raises NO "server restarted" notice.
    assert_eq!(desktop.model.open().reference(), Some(&reference));
    assert_eq!(
        desktop.model.drafts().text(&draft_key),
        "draft kept across restart"
    );
    assert!(
        desktop.model.notices().showing().is_none(),
        "desktop raises no 'server restarted' notice for its own Restart: {:?}",
        desktop.model.notices().showing()
    );

    // Attached TUI followed to Server #2, stays in the open Session, and DOES raise the notice.
    assert_eq!(tui.model.open().reference(), Some(&reference));
    assert_eq!(
        tui.model
            .notices()
            .showing()
            .map(|notice| notice.text.as_str()),
        Some(SERVER_RESTARTED),
        "another attached Client (TUI) raises the 'server restarted' notice"
    );

    // Let the Keeper take another look with Server #2 standing, then verify it started none of its own.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        keeper_launches.load(Ordering::SeqCst),
        0,
        "running Keeper must not launch a Server of its own during or after a Restart"
    );
}

/// Spec c2 regression: if a Manual stop lands while Restart is blocked in a slow shell read,
/// `start::serve` cancels the in-flight Restart immediately when the attached run ends so a
/// subsequent "Start server" starts cleanly without a stale `StartEvent::Stopped` wedging it.
#[cfg(unix)]
fn a_manual_stop_during_restart_shell_read_does_not_wedge_a_subsequent_start_server() {
    let channel = Channel::new("desktop-test-restart-manual-stop-mid-read");
    let plain_config = channel.client_config();
    let mut server1 = SpawnedServer::spawn(&channel);
    let first_health = server1.wait_ready(&plain_config);
    let _launched = Launched(plain_config.clone());

    let scratch = tempfile::tempdir().unwrap();
    let read_started = scratch.path().join("read-started");
    let count_file = scratch.path().join("count");
    // First invocation (during Restart) touches `read_started` and sleeps 1.5s;
    // second invocation (during subsequent "Start server") returns immediately.
    let shell = write_stand_in_shell(
        scratch.path(),
        "zsh",
        &format!(
            r#"cmd=""
while [ $# -gt 0 ]; do
    if [ "$1" = "-c" ]; then shift; cmd="$1"; break; fi
    shift
done
mark=$(printf '%s' "$cmd" | sed 's/^printf \([^;]*\);.*/\1/')
n=0
if [ -f '{count}' ]; then n=$(cat '{count}'); fi
n=$((n + 1))
printf '%s' "$n" > '{count}'
if [ "$n" -eq 1 ]; then
    touch '{started}'
    sleep 1.5
fi
printf '%s' "$mark"
printf 'PATH=/after/manual-stop/bin:/usr/bin\0'
printf '%s' "$mark"
"#,
            count = count_file.display(),
            started = read_started.display(),
        ),
    );
    let shell_env = shaman_desktop::shell_env::ShellEnvConfig::system()
        .with_shell_env(Some(shell))
        .with_passwd_shell(None)
        .with_home_dir(Some(scratch.path().to_owned()))
        .with_is_terminal(false)
        .with_interactive_timeout(Duration::from_secs(5));
    let carried = std::env::current_exe().expect("this executable");
    let start_config = StartConfig::new(plain_config.clone(), carried).with_shell_env(shell_env);

    let started = Started::with_start_config(start_config);
    let (_, attached_health) = started.until_attached();
    assert_eq!(
        attached_health.identity.instance_id,
        first_health.identity.instance_id
    );

    // Ask for Restart, wait until the slow shell read is actively running, then stop manually.
    started.requests.ask(StartRequest::Restart);
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while !read_started.exists() {
        assert!(
            Instant::now() < deadline,
            "stand-in shell never started during Restart"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(matches!(
        runtime().block_on(stop_server(&plain_config)),
        Ok(ServerStop::Stopped(_))
    ));
    loop {
        match started.next() {
            Said::Start(StartEvent::Stopped) => break,
            Said::Start(StartEvent::RestartStage(RestartStage::ReadingEnvironment))
            | Said::Server(_) => {}
            other => panic!("unexpected event while waiting for Manual stop: {other:?}"),
        }
    }

    // Ask for "Start server" right away: it must attach cleanly to Server #2 without a stale
    // StartEvent::Stopped from the cancelled Restart arriving to wedge it.
    started.requests.ask(StartRequest::Start);
    let (_stages, second_health, outcomes) = started.until_attached_with_shell_env();
    assert_ne!(
        second_health.identity.instance_id,
        first_health.identity.instance_id
    );
    assert_eq!(
        outcomes,
        [shaman_desktop::shell_env::ShellEnvOutcome::Clean]
    );
}
