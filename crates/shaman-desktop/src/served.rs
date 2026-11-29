//! The window against a real Server in this process, on a Channel of the test's own, whose one Provider is scripted:
//! the glue from what the run hands the window to a row drawn, end to end. The process's start attaches to the
//! Server and hands its client to the run, as the executable's does; each event the run hands crosses to the window,
//! drawn headless on the test's thread, by the one function that lands it there; and every reply goes back the way the
//! window's own does.
//!
//! The `shaman` the start carries is this test executable, as the Server's build is its build, so the start attaches
//! to the Server running and replaces nothing. A start never launches it here: the Server is ready before the start
//! looks, and the window is let go of, ending its run and the client with it, before the Server stops.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        AgentId, AgentIdentity, AgentSelection, ApprovalId, ApprovalPosture, CreateSessionRequest,
        Decision, ExecutionDirectory, InitialPrompt, ModelId, PromptId, ProviderId,
        QuestionnaireId, QuestionnaireSubmission, ServerShutdown, SessionId, SessionReference,
        ShutdownReason, SkillCatalog,
    },
    provider::{
        AttributedProviderEvent, ErrandFuture, ProviderDecisionDelivery, ProviderErrand,
        ProviderError, ProviderEvent, ProviderEventStream, ProviderFuture, ProviderInterruption,
        ProviderModelDiscovery, ProviderPostureApplication, ProviderRuntime, ProviderSession,
        ProviderSessionConnection, ProviderSessionRequest, ProviderSteerInput, ProviderSubagentId,
        ProviderTurnInput,
    },
    server::{self, RunningServer, ServerConfig, ServerTimings},
};
use shaman_client_runtime::RuntimeTimings;
use tokio::sync::mpsc as tokio_mpsc;

use crate::start::{ServerStart, StartConfig, StartEvent};
use crate::testing::{Opening, find, land, press, text_of};
use crate::whole_window::STOPPED;
use crate::window::Window;

/// The marker `src/main.rs` gives Shaman's executable, so the Server this test runs in process identifies its
/// executable, this one, without hashing the whole of it.
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__shaman"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".shaman"))]
static BUILD_ID: [u8; 32] = shaman_build_id::generate!();

/// How long a test waits for anything it must see.
const PROGRESS_DEADLINE: Duration = Duration::from_secs(20);

/// What a scripted Session's Provider sends.
type Script = tokio_mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>;

/// A Server of Shaman's own in this process, whose one Provider is scripted.
pub(crate) struct TestServer {
    state: tempfile::TempDir,
    config_root: tempfile::TempDir,
    channel: &'static str,
    pub(crate) server: RunningServer,
    provider: Arc<Scripted>,
    /// The Server's own user, who begins Sessions as one at the machine would.
    pub(crate) user: ManagedClient,
}

impl TestServer {
    pub(crate) async fn start(channel: &'static str) -> TestServer {
        let state = tempfile::tempdir().expect("the Server's state directory");
        let config_root = tempfile::tempdir().expect("the Server's config root");
        let provider = Arc::new(Scripted::default());
        let config = ServerConfig::new(state.path(), channel)
            .expect("a Channel")
            .with_config_dir(config_root.path());
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            ..ServerTimings::default()
        };
        let server = server::spawn_with_provider_and_timings(config, provider.clone(), timings)
            .await
            .expect("spawn the Server");
        TestServer {
            user: ManagedClient::connect(client_config(&state, &config_root, channel))
                .await
                .expect("attach the Server's own user"),
            state,
            config_root,
            channel,
            server,
            provider,
        }
    }

    /// What the window's start reaches this Server with.
    fn client_config(&self) -> ManagedClientConfig {
        client_config(&self.state, &self.config_root, self.channel)
    }

    /// Begins a Session in `workspace` with the Prompt `text`, as the Server's own user would.
    pub(crate) async fn begin(&self, workspace: &Path, text: &str) -> SessionId {
        self.user
            .create_session(CreateSessionRequest {
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: text.to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
            })
            .await
            .expect("begin a Session")
            .session
            .id
    }

    /// The Prompts each Turn has begun with so far.
    fn prompts(&self) -> Vec<String> {
        self.provider.prompts.lock().unwrap().clone()
    }

    /// The Approval Decisions delivered to the scripted Provider so far.
    fn decisions(&self) -> Vec<(ApprovalId, Decision)> {
        self.provider.decisions.lock().unwrap().clone()
    }

    /// What the Session the Server started first hears from its Provider.
    pub(crate) fn script(&self) -> Option<Script> {
        self.provider.scripts.lock().unwrap().first().cloned()
    }

    /// Deletes `session`, as the Server's own user would from elsewhere.
    async fn delete(&self, session: SessionId) {
        self.user
            .delete_session(session)
            .await
            .expect("delete the Session");
    }

    /// Stops the Server as its user does by hand.
    async fn stop_by_hand(&self) {
        let descriptor = self.server.descriptor().clone();
        let stopping = shaman::managed_client::loopback_http_client()
            .post(format!("{}/v1/server/stop", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&ServerShutdown {
                instance_id: descriptor.identity.instance_id,
                reason: ShutdownReason::Manual,
            })
            .send()
            .await
            .expect("ask the Server to stop");
        assert!(stopping.status().is_success(), "{}", stopping.status());
    }
}

fn client_config(
    state: &tempfile::TempDir,
    config_root: &tempfile::TempDir,
    channel: &str,
) -> ManagedClientConfig {
    ManagedClientConfig::new(state.path(), channel)
        .expect("a Channel")
        .with_config_dir(config_root.path())
        .with_startup_timeout(PROGRESS_DEADLINE)
        .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(50))
}

/// Has `script`'s Session's Provider say each of `events`, in order.
pub(crate) fn say(script: &Script, events: impl IntoIterator<Item = ProviderEvent>) {
    for event in events {
        script
            .send(Ok(event.into()))
            .expect("the scripted Session hears");
    }
}

/// The one Provider of a [`TestServer`]: each Session starts, scripted by the test, and each Turn begun is recorded
/// by its Prompt's text.
#[derive(Default)]
struct Scripted {
    scripts: Arc<Mutex<Vec<Script>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<Vec<(ApprovalId, Decision)>>>,
}

impl ProviderRuntime for Scripted {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new("none")
    }

    fn display_name(&self) -> &str {
        "none"
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async { Err(ProviderError::new("Model discovery is unavailable.")) })
    }

    fn skill_catalog(&self, _workspace: &Path) -> ProviderFuture<'_, SkillCatalog> {
        Box::pin(async { Err(ProviderError::new("No Skills are offered.")) })
    }

    fn start_session(
        &self,
        _request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        let scripts = self.scripts.clone();
        let prompts = self.prompts.clone();
        let decisions = self.decisions.clone();
        Box::pin(async move {
            let (script, events) = tokio_mpsc::unbounded_channel();
            scripts.lock().unwrap().push(script.clone());
            let events: ProviderEventStream =
                Box::pin(futures_util::stream::unfold(events, |mut events| async {
                    events.recv().await.map(|event| (event, events))
                }));
            Ok(ProviderSessionConnection::new(
                AgentIdentity {
                    agent: AgentId::new("scripted"),
                    selection: AgentSelection {
                        provider: ProviderId::new("none"),
                        model: ModelId::new("scripted"),
                        options: Vec::new(),
                    },
                },
                None,
                Arc::new(ScriptedSession {
                    script,
                    prompts,
                    decisions,
                }),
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

    fn supports_subagent_stop(&self) -> bool {
        false
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// A scripted Session's Provider side: it takes every Turn, recording its Prompt.
struct ScriptedSession {
    script: Script,
    prompts: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<Vec<(ApprovalId, Decision)>>>,
}

impl ProviderSession for ScriptedSession {
    fn update_approval_posture(
        &self,
        _posture: ApprovalPosture,
        _has_active_work: bool,
    ) -> ProviderFuture<'_, ProviderPostureApplication> {
        Box::pin(async { Ok(ProviderPostureApplication::NextTurn) })
    }

    fn submit_decision(
        &self,
        id: ApprovalId,
        decision: Decision,
    ) -> ProviderFuture<'_, ProviderDecisionDelivery> {
        self.decisions.lock().unwrap().push((id, decision));
        Box::pin(async { Ok(ProviderDecisionDelivery::complete()) })
    }

    fn submit_questionnaire(
        &self,
        _id: QuestionnaireId,
        _submission: QuestionnaireSubmission,
    ) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn start_turn(&self, input: ProviderTurnInput) -> ProviderFuture<'_, ()> {
        if let Some(prompt) = input.input.prompt {
            self.prompts.lock().unwrap().push(prompt.text);
        }
        Box::pin(async { Ok(()) })
    }

    fn steer_turn(&self, _input: ProviderSteerInput) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption> {
        let _ = self.script.send(Ok(ProviderEvent::TurnInterrupted.into()));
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

/// A window drawn headless on the test's thread, its start attached to `server` and handing it its run, as the
/// executable's window is.
struct Served {
    rt: Runtime<Window>,
    landed: mpsc::Receiver<StartEvent>,
    _start: ServerStart,
}

impl Served {
    fn on(server: &TestServer) -> Served {
        let opened = Opening::new().on(server.channel).open();
        let (to_window, landed) = mpsc::channel();
        let to_window = Mutex::new(to_window);
        let config = StartConfig::new(
            server.client_config(),
            std::env::current_exe().expect("this executable"),
        )
        .with_runtime_timings(RuntimeTimings {
            reconnect_grace: Duration::from_millis(5),
            tick: Duration::from_millis(5),
        });
        let start = ServerStart::spawn(
            Ok(config),
            opened.requests,
            Arc::new(move |event| {
                let _ = to_window.lock().unwrap().send(event);
            }),
        )
        .expect("the start's thread");
        Served {
            rt: opened.rt,
            landed,
            _start: start,
        }
    }

    /// Lands what the start and its run have said so far, each by the one function that lands it, and draws a frame.
    fn pump(&mut self) {
        while let Ok(event) = self.landed.try_recv() {
            land(&mut self.rt, event);
        }
        self.rt.frame(1.0 / 60.0);
    }

    /// Lands what is said until the window answers `ready`.
    fn until<T>(&mut self, what: &str, mut ready: impl FnMut(&Runtime<Window>) -> Option<T>) -> T {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            self.pump();
            if let Some(answer) = ready(&self.rt) {
                return answer;
            }
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the window go, as the app's closing does, and waits for its start to end with it, which lets go of the
    /// client: what the start says meanwhile is passed over.
    fn close(self) {
        let Served { rt, landed, _start } = self;
        drop(rt);
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        while Instant::now() < deadline {
            match landed.recv_timeout(Duration::from_millis(50)) {
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        panic!("the start did not end with its window");
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime")
}

/// A Workspace for the scripted Sessions, made under `holder`.
fn workspace(holder: &tempfile::TempDir) -> PathBuf {
    let workspace = holder.path().join("scripted");
    std::fs::create_dir_all(&workspace).expect("make the Workspace");
    workspace
}

/// The text drawn in the row keyed `row`, if it is drawn.
fn row_text(rt: &Runtime<Window>, row: &str) -> Option<String> {
    crate::testing::said_by(rt, &crate::transcript::text_key(row))
}

/// The key of the row of the open Session's Transcript whose unit is a Message saying `said`, as the model holds it.
fn row_saying(rt: &Runtime<Window>, said: &str) -> Option<String> {
    let snapshot = rt.state.model.open().snapshot()?;
    let message = snapshot
        .messages
        .iter()
        .find(|message| message.content == said)?;
    Some(shaman_client_model::transcript::UnitKey::Message(message.id).to_string())
}

#[test]
fn a_reader_opens_a_session_watches_its_turn_stream_in_and_sends_a_prompt_the_agent_answers() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-first-window"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let session = tokio.block_on(server.begin(&workspace(&holder), "Draw the first window"));
    let mut served = Served::on(&server);

    // This machine's Sessions are listed, and the reader opens one.
    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    // Its name is its Title, then its Standing in words.
    assert!(
        crate::testing::element(&served.rt, &row)
            .label
            .is_some_and(|label| label.starts_with("Draw the first window")),
    );
    press(&mut served.rt, &row);
    let asked = served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot()?;
        row_saying(rt, "Draw the first window")
    });
    assert_eq!(
        row_text(&served.rt, &asked).as_deref(),
        Some("Draw the first window")
    );

    // A Turn streams in at the foot.
    let script = served.until("the Session's Provider starts", |_| server.script());
    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Looking at the window".to_owned(),
            },
        ],
    );
    let answer = served.until("the answer streams in", |rt| {
        row_saying(rt, "Looking at the window")
    });
    served.until("the answer's row is drawn", |rt| row_text(rt, &answer));
    let foot = |rt: &Runtime<Window>| {
        rt.state
            .model
            .transcript_rows()
            .and_then(|rows| rows.rows().last().map(|row| row.key.to_string()))
    };
    assert_eq!(foot(&served.rt), Some(answer.clone()), "at the foot");
    say(
        &script,
        [
            ProviderEvent::AgentMessageDelta {
                content: " first.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );
    served.until("the answer grows as it streams", |rt| {
        (row_text(rt, &answer)? == "Looking at the window first.").then_some(())
    });

    // The reader sends a Prompt, which reaches the Agent, and the Agent answers it.
    press(&mut served.rt, "composer");
    served.rt.key(KeyEvent {
        key: Key::Text("Now the composer".to_owned()),
        mods: Mods::default(),
    });
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.until("the Prompt reaches the Agent", |_| {
        (server.prompts().len() == 2).then_some(())
    });
    assert_eq!(
        server.prompts(),
        ["Draw the first window", "Now the composer"]
    );
    served.until("the Prompt is read back as its Message", |rt| {
        row_text(rt, &row_saying(rt, "Now the composer")?)
    });
    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "The composer is drawn.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );
    let answered = served.until("the Agent's answer is drawn at the foot", |rt| {
        let row = row_saying(rt, "The composer is drawn.")?;
        row_text(rt, &row)?;
        Some(row)
    });
    assert_eq!(foot(&served.rt), Some(answered));
    assert_eq!(served.rt.state.composer.text, "");
    served.close();
    drop(server);
}

#[test]
fn a_manual_stop_once_attached_stands_the_window_stopped() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-first-window-stop"));
    let mut served = Served::on(&server);
    served.until("the window is attached", |rt| find(rt, "sessions"));

    tokio.block_on(server.stop_by_hand());
    served.until("the window stands stopped", |rt| find(rt, "stopped"));
    assert_eq!(text_of(&served.rt, "state-title"), STOPPED);
    assert!(
        served.rt.state.replier.is_none(),
        "the run is let go of, and nothing more crosses"
    );
    served.close();
}

#[test]
fn try_again_after_the_open_session_was_deleted_says_it_cannot_be_read() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-first-window-deleted"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let session = tokio.block_on(server.begin(&workspace(&holder), "Draw the first window"));
    let mut served = Served::on(&server);
    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    // Its Turn settles, so the Session can be deleted.
    let script = served.until("the Session's Provider starts", |_| server.script());
    say(&script, [ProviderEvent::TurnCompleted]);
    served.until("the Session is at rest", |rt| {
        let snapshot = rt.state.model.open().snapshot()?;
        snapshot.session.working_since.is_none().then_some(())
    });

    // The run ends, as one whose client stopped does: it carries nothing out after its end, and says so.
    served.rt.update(|window, _| {
        let whereabouts = window.whereabouts();
        let replier = window.replier.as_mut().expect("a run");
        replier.send(shaman_client_runtime::Reply::asking(
            whereabouts,
            [crate::run::Ask::Exit],
        ));
    });
    land(
        &mut served.rt,
        StartEvent::Failed(crate::start::StartFailure {
            cause: crate::start::Cause::Ended,
            error: Some("the managed client stopped".to_owned()),
            log: None,
            log_tail: None,
        }),
    );
    // Meanwhile the Session is deleted elsewhere, and the reader tries again on the same Server.
    tokio.block_on(server.delete(session));
    press(&mut served.rt, "try-again");

    served.until("the window says the Session cannot be read", |rt| {
        find(rt, "opening-error")
    });
    assert!(find(&served.rt, "band-title").is_none());
    served.close();
}

#[test]
fn a_first_prompt_from_the_landing_shows_a_provisional_session_the_server_moves_on() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-landing"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let directory = workspace(&holder);
    let mut served = Served::on(&server);
    // The window stands in the Workspace, as one its reader chose would; its Server says where that is.
    served.rt.update({
        let directory = directory.clone();
        move |window, _| {
            *window.model.landing_mut() = shaman_client_model::landing::Landing::at(directory);
        }
    });
    served.until("the Landing's place is resolved", |rt| {
        rt.state.resolution.is_answered().then_some(())
    });
    let named = text_of(&served.rt, "reading-workspace-text");
    assert!(
        named.ends_with("scripted"),
        "by its presented root: {named}"
    );

    // The reader writes the first Prompt and sends it: the Provisional Session shows at once, before any answer.
    press(&mut served.rt, "composer");
    served.rt.key(KeyEvent {
        key: Key::Text("Begin from the Landing".to_owned()),
        mods: Mods::default(),
    });
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    let claim = served
        .rt
        .state
        .model
        .provisional()
        .expect("the Provisional Session")
        .clone();
    let bubble = crate::landing::prompt_key(&claim);
    assert_eq!(
        row_text(&served.rt, &bubble).as_deref(),
        Some("Begin from the Landing")
    );
    assert_eq!(
        text_of(&served.rt, "working-indicator-label"),
        shaman_client_model::working::WorkingState::Working.label()
    );
    assert!(find(&served.rt, "working-indicator-detail").is_none());
    assert_eq!(text_of(&served.rt, "band-title"), "Begin from the Landing");
    assert!(
        crate::testing::said_by(&served.rt, "composer-button")
            .is_some_and(|said| said.starts_with(crate::composer::STOP))
    );

    // The Server answers with the Session, which takes the view's place: its Prompt reaches the Agent, the indicator
    // counts its time, and the Sidebar lists its row. The keys stay in the composer throughout.
    let session = served.until("the Session arrives", |rt| {
        rt.state.model.open().snapshot()?;
        rt.state.model.open().reference().cloned()
    });
    assert!(served.rt.state.model.provisional().is_none());
    served.until("its Prompt reaches the Agent", |_| {
        (server.prompts() == ["Begin from the Landing"]).then_some(())
    });
    served.until("the indicator counts its time", |rt| {
        find(rt, "working-indicator-detail")
    });
    let row = crate::sessions::key_of(&session);
    served.until("the Sidebar lists its row", |rt| find(rt, &row));
    assert!(
        crate::testing::element(&served.rt, &row)
            .label
            .as_deref()
            .is_some_and(|label| label.starts_with("Begin from the Landing"))
    );
    assert!(
        served
            .rt
            .elements()
            .into_iter()
            .any(|element| element.focused && element.key.as_deref() == Some("composer")),
        "the keys are in the composer"
    );
    assert_eq!(
        server.provider.scripts.lock().unwrap().len(),
        1,
        "one Session was begun"
    );
    served.close();
    drop(server);
}

/// A window attached to `server`, its Landing standing in a Workspace of its own, resolved; answers the window and the
/// directory that holds the Workspace.
fn on_its_landing(server: &TestServer) -> (Served, tempfile::TempDir) {
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let directory = workspace(&holder);
    let mut served = Served::on(server);
    served.rt.update(move |window, _| {
        *window.model.landing_mut() = shaman_client_model::landing::Landing::at(directory);
    });
    served.until("the Landing's place is resolved", |rt| {
        rt.state.resolution.is_answered().then_some(())
    });
    (served, holder)
}

/// The reader writes `said` on the Landing and sends it with Return.
fn sends_first_prompt(served: &mut Served, said: &str) {
    press(&mut served.rt, "composer");
    served.rt.key(KeyEvent {
        key: Key::Text(said.to_owned()),
        mods: Mods::default(),
    });
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
}

/// The window's run ends, as one whose client stopped does, carrying out nothing it is asked after this.
fn run_ends(served: &mut Served) {
    served.rt.update(|window, _| {
        let whereabouts = window.whereabouts();
        let replier = window.replier.as_mut().expect("a run");
        replier.send(shaman_client_runtime::Reply::asking(
            whereabouts,
            [crate::run::Ask::Exit],
        ));
    });
}

/// The run's end lands, and the reader tries again, on the same Server.
fn tries_again(served: &mut Served) {
    land(
        &mut served.rt,
        StartEvent::Failed(crate::start::StartFailure {
            cause: crate::start::Cause::Ended,
            error: Some("the managed client stopped".to_owned()),
            log: None,
            log_tail: None,
        }),
    );
    press(&mut served.rt, "try-again");
}

#[test]
fn a_session_begun_as_the_run_ended_is_taken_up_by_the_next_run_and_not_begun_twice() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-landing-cut-off-held"));
    let (mut served, _holder) = on_its_landing(&server);
    sends_first_prompt(&mut served, "Begin as the run ends");
    let claim = served
        .rt
        .state
        .model
        .provisional()
        .expect("the claim")
        .session_id();
    // The Server begins the Session; its answer is never taken, as the run ends before it lands.
    served.until("the Server begins the Session", |_| {
        (server.provider.scripts.lock().unwrap().len() == 1).then_some(())
    });
    run_ends(&mut served);
    tries_again(&mut served);

    let session = served.until("the next run takes the Session up", |rt| {
        rt.state.model.open().snapshot()?;
        rt.state.model.open().reference().cloned()
    });
    assert_eq!(session.session_id, claim, "the Session the claim asked for");
    assert!(served.rt.state.model.provisional().is_none());
    assert_eq!(
        server.provider.scripts.lock().unwrap().len(),
        1,
        "one Session was begun"
    );
    served.close();
    drop(server);
}

#[test]
fn a_session_not_begun_as_the_run_ended_is_begun_by_the_next_run() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-landing-cut-off-not-begun"));
    let (mut served, _holder) = on_its_landing(&server);
    // The run ends before it carries the creation out.
    run_ends(&mut served);
    sends_first_prompt(&mut served, "Begin after the run ends");
    assert!(served.rt.state.model.provisional().is_some());
    tries_again(&mut served);

    served.until("the next run begins the Session", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    assert!(served.rt.state.model.provisional().is_none());
    assert_eq!(server.provider.scripts.lock().unwrap().len(), 1);
    served.close();
    drop(server);
}

#[test]
fn a_real_servers_approval_presents_and_delivers_its_decision() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-approval-served"));
    let (mut served, _holder) = on_its_landing(&server);
    sends_first_prompt(&mut served, "Run cargo test with approval");
    served.until("the Session lands", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    let script = served.until("the Provider starts", |_| server.script());
    let approval_id = ApprovalId::new();
    say(
        &script,
        [ProviderEvent::ApprovalRequested {
            approval: shaman::protocol::Approval {
                id: approval_id,
                subject: shaman::protocol::ApprovalSubject::Command {
                    command: "cargo test".to_owned(),
                    cwd: None,
                    actions: Vec::new(),
                },
                reason: Some("Verify tests".to_owned()),
            },
            tool_activity_id: None,
        }],
    );

    served.until("the Approval presents itself", |rt| {
        find(rt, crate::approval::APPROVAL_PANEL_KEY)
    });
    // Advance past the arming guard, then press '1' to Accept once.
    served.rt.frame(0.3);
    served.rt.key(KeyEvent {
        key: Key::Text("1".to_owned()),
        mods: Mods::default(),
    });
    served.rt.frame(0.0);

    served.until("the Provider receives the Decision", |_| {
        (server.decisions() == [(approval_id, Decision::Accept)]).then_some(())
    });
    served.until("the Approval panel closes once settled", |rt| {
        find(rt, crate::approval::APPROVAL_PANEL_KEY)
            .is_none()
            .then_some(())
    });
    served.close();
    drop(server);
}
