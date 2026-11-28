//! What the runtime's tests stand on: a real Server of Shaman's own in
//! process, on a Channel of the test's own, whose one Provider is scripted;
//! and a Client that is neither the TUI nor a window, whose model lives on a
//! thread of its own, as a window's lives on its main thread.

#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        AgentId, AgentIdentity, AgentSelection, ApprovalId, ApprovalPosture, CreateSessionRequest,
        Decision, ExecutionDirectory, InitialPrompt, ModelId, PromptId, ProviderId,
        QuestionnaireId, QuestionnaireSubmission, ServerShutdown, SessionId, ShutdownReason,
        SkillCatalog, Workspace,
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
use shaman_client_model::{
    client::ClientModel,
    entrance::{Applied, ClientEvent, ReaderAct},
    keys::Moment,
    listing::{SessionListScope, SessionListSurface, SessionListing},
};
use shaman_client_runtime::{
    Ask, Client, Event, Holder, Reach, Reply, Runtime, RuntimeEvent, RuntimeRequest,
    RuntimeTimings, Standing, Wants,
};
use tokio::sync::{mpsc, oneshot};

/// The marker `src/main.rs` gives Shaman's executable, so a Server a test
/// starts in process identifies this test binary without hashing the whole
/// of it.
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__shaman"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".shaman"))]
static BUILD_ID: [u8; 32] = shaman_build_id::generate!();

/// How long a test waits for anything it must see.
pub const PROGRESS_DEADLINE: Duration = Duration::from_secs(20);

/// What a scripted Session's Provider sends, the latest started last.
pub type Script = mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>;

/// A Server of Shaman's own in process, whose one Provider is scripted: each
/// Session it starts hands the test its [`Script`], and every Turn begun the
/// text of its Prompt.
pub struct TestServer {
    state: tempfile::TempDir,
    config_root: tempfile::TempDir,
    channel: String,
    server: Option<RunningServer>,
    provider: Arc<Scripted>,
    /// The Server's own user, who begins Sessions as one at the machine
    /// would.
    user: ManagedClient,
}

impl TestServer {
    pub async fn start(channel: &str) -> Self {
        let state = tempfile::tempdir().expect("create the Server's state directory");
        let config_root = tempfile::tempdir().expect("create the Server's config root");
        let provider = Arc::new(Scripted::default());
        let server = spawn(&state, &config_root, channel, provider.clone()).await;
        let user = connect(&client_config(&state, channel)).await;
        Self {
            state,
            config_root,
            channel: channel.to_owned(),
            server: Some(server),
            provider,
            user,
        }
    }

    /// A managed Client of this Server, as a Client starting on the machine
    /// would reach it.
    pub async fn connect(&self) -> ManagedClient {
        connect(&client_config(&self.state, &self.channel)).await
    }

    /// Begins a Session in `workspace` with the Prompt `text`, as the
    /// Server's own user would.
    pub async fn begin(&self, workspace: &Path, text: &str) -> SessionId {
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

    /// What the scripted Session this Server started last hears from its
    /// Provider, once one has started after `started` others.
    pub async fn script_after(&self, started: usize) -> Script {
        until("a scripted Session starts", || {
            self.provider.scripts.lock().unwrap().get(started).cloned()
        })
        .await
    }

    /// The text of each Prompt a Turn began with, once there are `count`.
    pub async fn prompts_until(&self, count: usize) -> Vec<String> {
        until("the Prompts reach the Provider", || {
            let prompts = self.provider.prompts.lock().unwrap().clone();
            (prompts.len() >= count).then_some(prompts)
        })
        .await
    }

    /// Replaces this Server with another of the same build on the same
    /// Channel and state, as a newer `shaman` launched would: the one
    /// running is told it is being replaced, stops, and the other starts in
    /// its place.
    pub async fn replace(&mut self) {
        let server = self.server.take().expect("a Server is running");
        let descriptor = server.descriptor().clone();
        let stopping = shaman::managed_client::loopback_http_client()
            .post(format!("{}/v1/server/stop", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&ServerShutdown {
                instance_id: descriptor.identity.instance_id,
                reason: ShutdownReason::Replacement,
            })
            .send()
            .await
            .expect("ask the Server to stop for its replacement");
        assert!(
            stopping.status().is_success(),
            "the Server takes its replacement: {}",
            stopping.status()
        );
        server.shutdown().await.expect("the replaced Server stops");
        self.server = Some(
            spawn(
                &self.state,
                &self.config_root,
                &self.channel,
                self.provider.clone(),
            )
            .await,
        );
    }
}

async fn spawn(
    state: &tempfile::TempDir,
    config_root: &tempfile::TempDir,
    channel: &str,
    provider: Arc<Scripted>,
) -> RunningServer {
    let config = ServerConfig::new(state.path(), channel)
        .expect("configure the Server")
        .with_config_dir(config_root.path());
    let timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        ..ServerTimings::default()
    };
    server::spawn_with_provider_and_timings(config, provider, timings)
        .await
        .expect("spawn the Server")
}

fn client_config(state: &tempfile::TempDir, channel: &str) -> ManagedClientConfig {
    ManagedClientConfig::new(state.path(), channel)
        .expect("configure the Client")
        .with_startup_timeout(PROGRESS_DEADLINE)
        .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(50))
}

async fn connect(config: &ManagedClientConfig) -> ManagedClient {
    ManagedClient::connect(config.clone())
        .await
        .expect("attach the Client")
}

/// Waits, a few milliseconds at a time, for `ready` to answer.
pub async fn until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(answer) = ready() {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"))
}

/// Has `script`'s Session's Provider say each of `events`, in order.
pub fn say(script: &Script, events: impl IntoIterator<Item = ProviderEvent>) {
    for event in events {
        script
            .send(Ok(event.into()))
            .expect("the scripted Session hears");
    }
}

/// The one Provider of a [`TestServer`]: each Session starts, scripted by
/// the test, and each Turn begun is recorded by its Prompt's text.
#[derive(Default)]
struct Scripted {
    scripts: Arc<Mutex<Vec<Script>>>,
    prompts: Arc<Mutex<Vec<String>>>,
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
        Box::pin(async move {
            let (script, events) = mpsc::unbounded_channel();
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
                Arc::new(ScriptedSession { script, prompts }),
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

/// A scripted Session's Provider side: it takes every Turn, recording its
/// Prompt, and stops a Turn by saying so.
struct ScriptedSession {
    script: Script,
    prompts: Arc<Mutex<Vec<String>>>,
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
        _id: ApprovalId,
        _decision: Decision,
    ) -> ProviderFuture<'_, ProviderDecisionDelivery> {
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

/// What the test Client supplies the runtime: a clipboard that holds
/// nothing, links it only counts, and an Attachment's bytes as its picture.
#[derive(Default)]
pub struct Supplied {
    links: Arc<Mutex<Vec<String>>>,
}

impl Client for Supplied {
    type Request = ();
    type Answer = ();
    type PictureAsk = ();
    type Picture = Vec<u8>;

    fn carry_out(&mut self, (): (), _reach: Reach<'_, ()>) {}

    fn read_clipboard(
        &mut self,
        done: Box<dyn FnOnce(shaman_client_model::attachments::ClipboardRead) + Send>,
    ) {
        done(shaman_client_model::attachments::ClipboardRead::Empty);
    }

    fn open_link(&mut self, target: &str) {
        self.links.lock().unwrap().push(target.to_owned());
    }

    fn picture(_ask: &(), bytes: Vec<u8>) -> anyhow::Result<Vec<u8>> {
        Ok(bytes)
    }
}

pub type TestAsk = Ask<Supplied>;

/// What the test Client's thread holds: its model, and the listing of
/// Sessions it opens one from, as a window's state would.
pub struct Held {
    pub model: ClientModel,
    pub listing: SessionListing,
    /// Every event the model was handed, by what kind it was, so a test can
    /// say what the runtime handed over.
    pub handed: Vec<&'static str>,
}

impl Held {
    fn new(workspace: &Path) -> Self {
        let workspace = Workspace::directory(workspace.to_owned());
        Self {
            model: ClientModel::new(workspace.clone()),
            // Every Workspace's, so the listing is not narrowed by how this
            // platform spells the Workspace's directory.
            listing: SessionListing::scoped(
                SessionListSurface::SessionPicker,
                workspace,
                SessionListScope::AllWorkspaces,
            ),
            handed: Vec::new(),
        }
    }

    pub fn standing(&self) -> Standing {
        Standing {
            outlook: self.model.outlook().clone(),
            session: self.model.open().reference().cloned(),
        }
    }

    fn wants(&self) -> Wants {
        Wants::default()
    }

    /// Applies one event the runtime handed over, and answers what it came
    /// to.
    fn take(&mut self, event: Event<Supplied>) -> Reply<Supplied> {
        let asks = match event {
            Event::Runtime(event) => self.take_runtime(event),
            Event::Picture { .. } | Event::Own(()) => Vec::new(),
        };
        Reply::asking(self.standing(), asks).wanting(self.wants())
    }

    fn take_runtime(&mut self, event: RuntimeEvent) -> Vec<TestAsk> {
        let moment = moment();
        let applied = match event {
            RuntimeEvent::Lifecycle(event) => {
                self.handed.push("lifecycle");
                let applied = self.apply(ClientEvent::Lifecycle {
                    event: Box::new(event),
                    worktree_intended: false,
                    moment,
                });
                let mut asks = asks_of(applied);
                if self.model.open().reference().is_none() {
                    asks.push(Ask::Runtime(RuntimeRequest::Detach));
                }
                return asks;
            }
            RuntimeEvent::Catalog { origin, event }
            | RuntimeEvent::SessionStreamSaid { origin, event } => {
                self.handed.push("catalog");
                self.apply(ClientEvent::Catalog {
                    origin,
                    event: Box::new(event),
                    moment,
                })
            }
            RuntimeEvent::Session(event) => {
                self.handed.push("session");
                self.apply(ClientEvent::Session { event, moment })
            }
            RuntimeEvent::SessionStreamEnded => {
                self.handed.push("session ended");
                return self
                    .model
                    .open()
                    .reference()
                    .cloned()
                    .map(|open| Ask::Runtime(RuntimeRequest::Subscribe(open)))
                    .into_iter()
                    .collect();
            }
            RuntimeEvent::SessionAttached { snapshot, .. } => {
                self.handed.push("attached");
                self.apply(ClientEvent::SessionAttached { snapshot, moment })
            }
            RuntimeEvent::SessionAttachFailed { error, .. } => {
                self.handed.push("attach failed");
                self.apply(ClientEvent::SessionAttachFailed(error))
            }
            RuntimeEvent::SessionCreated(snapshot) => {
                self.handed.push("created");
                self.apply(ClientEvent::SessionCreated { snapshot, moment })
            }
            RuntimeEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            } => self.apply(ClientEvent::SessionCreationFailed {
                prompt_id,
                code,
                error,
            }),
            RuntimeEvent::PromptAdmitted { session, prompt_id } => {
                self.handed.push("admitted");
                self.apply(ClientEvent::PromptAdmitted { session, prompt_id })
            }
            RuntimeEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => self.apply(ClientEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            }),
            RuntimeEvent::SessionsListed { request, sessions } => {
                self.handed.push("listed");
                self.listing.load(&request, sessions);
                return Vec::new();
            }
            RuntimeEvent::SessionOperationFailed { asked_from, error } => {
                self.apply(ClientEvent::SessionOperationFailed { asked_from, error })
            }
            RuntimeEvent::Tick => self.apply(ClientEvent::Tick(moment)),
            _ => return Vec::new(),
        };
        asks_of(applied)
    }

    fn apply(&mut self, event: ClientEvent) -> Applied {
        self.model.apply(event).expect("the event lands")
    }

    /// Asks for the Sessions listed.
    pub fn list(&mut self) -> Vec<TestAsk> {
        vec![Ask::Runtime(RuntimeRequest::ListSessions(
            self.listing.refresh(),
        ))]
    }

    /// Opens the Session the listing holds as `session`, as a reader
    /// choosing its row would.
    pub fn open(&mut self, session: SessionId) -> Vec<TestAsk> {
        let reference = self
            .listing
            .sessions()
            .iter()
            .find(|listed| listed.reference().session_id == session)
            .expect("the Session is listed")
            .reference()
            .clone();
        let mut asks = asks_of(self.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            reference.clone(),
        ))));
        asks.push(Ask::Runtime(RuntimeRequest::ViewAndAttach(reference)));
        asks
    }

    /// Writes `text` into the draft in view and submits it, as a reader
    /// would, from a Landing standing in `workspace`.
    pub fn submit(&mut self, text: &str, workspace: &Path) -> Vec<TestAsk> {
        let key = self.model.draft_in_view();
        let draft = self.model.drafts_mut().draft_mut(key);
        let end = draft.text().len();
        draft.replace(end..end, text).expect("the end is a span");
        asks_of(self.apply(ClientEvent::Reader(ReaderAct::Submit {
            delivery: shaman::protocol::PromptDelivery::Steer,
            landing: shaman_client_model::submission::LandingPlace {
                execution_directory: Some(workspace.to_owned()),
                execution_status: shaman::protocol::ExecutionDirectoryStatus::Available,
                new_worktree: None,
                resolving: None,
            },
        })))
    }

    /// The text of every Message the open Session's Transcript holds.
    pub fn messages(&self) -> Vec<String> {
        self.model
            .open()
            .snapshot()
            .map(|snapshot| {
                snapshot
                    .messages
                    .iter()
                    .map(|message| message.content.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// What to ask of a Server for what the model said an event came to.
fn asks_of(applied: Applied) -> Vec<TestAsk> {
    let mut asks = Vec::new();
    if applied.ended.is_some() {
        asks.push(Ask::Runtime(RuntimeRequest::EndSubscription));
    }
    if applied.left {
        asks.push(Ask::Runtime(RuntimeRequest::LeaveSession));
    }
    if applied.transition != shaman_client_model::entrance::ClientTransition::Continue {
        asks.push(Ask::Model(applied.transition));
    }
    asks
}

fn moment() -> Moment {
    Moment {
        now: Instant::now(),
        sessions_beneath_working: false,
    }
}

/// What reaches the test Client's thread.
enum Message {
    Event(Box<Event<Supplied>>, oneshot::Sender<Reply<Supplied>>),
    Do(Box<dyn FnOnce(&mut Held) + Send>),
}

/// The test Client as the runtime reaches it: each event crosses to the
/// thread its model lives on, and the reply crosses back.
struct Crossing(std::sync::mpsc::Sender<Message>);

impl Holder<Supplied> for Crossing {
    fn apply(
        &mut self,
        event: Event<Supplied>,
    ) -> impl std::future::Future<Output = Option<Reply<Supplied>>> + Send {
        let (reply, replied) = oneshot::channel();
        let sent = self.0.send(Message::Event(Box::new(event), reply)).is_ok();
        async move {
            if !sent {
                return None;
            }
            replied.await.ok()
        }
    }
}

/// A Client that is neither the TUI nor a window: its model lives on a
/// thread of its own, the runtime runs on the test's tokio runtime, and the
/// two meet only by what crosses between them.
pub struct TestClient {
    to_model: std::sync::mpsc::Sender<Message>,
    acts: mpsc::UnboundedSender<Reply<Supplied>>,
    running: tokio::task::JoinHandle<anyhow::Result<()>>,
    model_thread: Option<std::thread::JoinHandle<()>>,
}

impl TestClient {
    /// Starts a Client reading its Servers through `managed`, its Landing
    /// standing in `workspace`.
    pub fn start(managed: ManagedClient, workspace: &Path) -> Self {
        Self::start_with(managed, workspace, RuntimeTimings::default())
    }

    pub fn start_with(managed: ManagedClient, workspace: &Path, timings: RuntimeTimings) -> Self {
        let workspace: PathBuf = workspace.to_owned();
        let (to_model, messages) = std::sync::mpsc::channel::<Message>();
        let model_thread = std::thread::spawn(move || {
            let mut held = Held::new(&workspace);
            while let Ok(message) = messages.recv() {
                match message {
                    Message::Event(event, reply) => {
                        let _ = reply.send(held.take(*event));
                    }
                    Message::Do(act) => act(&mut held),
                }
            }
        });
        let (acts, acted) = mpsc::unbounded_channel();
        let runtime = Runtime::new(managed, Supplied::default(), Standing::default(), timings);
        let running = tokio::spawn(runtime.run(Crossing(to_model.clone()), acted));
        Self {
            to_model,
            acts,
            running,
            model_thread: Some(model_thread),
        }
    }

    /// Reads what the model holds, on its own thread.
    pub async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Held) -> T + Send + 'static,
    ) -> T {
        let (answer, answered) = oneshot::channel();
        self.to_model
            .send(Message::Do(Box::new(move |held| {
                let _ = answer.send(read(held));
            })))
            .expect("the model's thread runs");
        answered.await.expect("the model's thread answers")
    }

    /// Waits until what the model holds answers `ready`.
    pub async fn until<T: Send + 'static>(
        &self,
        what: &str,
        ready: impl Fn(&Held) -> Option<T> + Send + Sync + 'static,
    ) -> T {
        let ready = Arc::new(ready);
        tokio::time::timeout(PROGRESS_DEADLINE, async {
            loop {
                let ready = ready.clone();
                if let Some(answer) = self.read(move |held| ready(held)).await {
                    return answer;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting until {what}"))
    }

    /// Does what a reader did, on the model's thread, and hands the runtime
    /// what it asks.
    pub async fn act(&self, act: impl FnOnce(&mut Held) -> Vec<TestAsk> + Send + 'static) {
        let acts = self.acts.clone();
        let (done, acted) = oneshot::channel();
        self.to_model
            .send(Message::Do(Box::new(move |held| {
                let asks = act(held);
                let reply = Reply::asking(held.standing(), asks).wanting(held.wants());
                let _ = acts.send(reply);
                let _ = done.send(());
            })))
            .expect("the model's thread runs");
        acted.await.expect("the model's thread acts");
    }

    /// Ends the run: the runtime stops, and the model's thread with it.
    pub async fn stop(mut self) {
        let _ = self
            .acts
            .send(Reply::asking(Standing::default(), [Ask::Exit]));
        self.running
            .await
            .expect("the runtime's task ends")
            .expect("the runtime ends cleanly");
        drop(self.to_model);
        if let Some(thread) = self.model_thread.take() {
            thread.join().expect("the model's thread ends");
        }
    }
}
