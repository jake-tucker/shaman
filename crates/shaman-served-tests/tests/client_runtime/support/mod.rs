//! What the runtime's tests stand on: a real Server of Shaman's own in
//! process, on a Channel of the test's own, whose one Provider is scripted;
//! and a Client that is neither the TUI nor the desktop app, whose model
//! lives on a thread of its own, as the desktop app's lives on its main
//! thread.

#![allow(dead_code)]

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use shaman::{
    forge::ForgeAccess,
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        AgentId, AgentIdentity, AgentSelection, ApprovalId, ApprovalPosture, CreateSessionRequest,
        Decision, ExecutionDirectory, InitialPrompt, IssueInviteRequest, ModelId, Origin, PromptId,
        ProviderId, QuestionnaireId, QuestionnaireSubmission, RedeemInviteRequest, ServerShutdown,
        SessionId, SettingMutation, ShutdownReason, SkillCatalog, Way, Workspace,
    },
    provider::{
        AttributedProviderEvent, ErrandFuture, ProviderDecisionDelivery, ProviderErrand,
        ProviderError, ProviderEvent, ProviderEventStream, ProviderFuture, ProviderInterruption,
        ProviderModelDiscovery, ProviderPostureApplication, ProviderQuestionnaireDelivery,
        ProviderRuntime, ProviderSession, ProviderSessionConnection, ProviderSessionRequest,
        ProviderSteerInput, ProviderSubagentId, ProviderTurnInput,
    },
    server::{self, RunningServer, ServerConfig, ServerTimings},
};
use shaman_client_model::{
    client::ClientModel,
    entrance::{Applied, ClientEvent, ReaderAct},
    forge_media::{ForgeMedia, ForgeMediaBytes, ForgeMediaFailure, ForgeMediaRequest},
    listing::{SessionListScope, SessionListSurface, SessionListing},
};
use shaman_client_runtime::{
    Ask, Client, Event, Handed, OwnRequestContext, Replier, Reply, Runtime, RuntimeEvent,
    RuntimeRequest, RuntimeTimings, Ticket, Wants, Whereabouts, owed, taking,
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
    pub fn transport(&self) -> shaman::server::ServingTransportSeam {
        self.server.as_ref().unwrap().serving_transport_seam()
    }
    pub fn invite_requests(&self) -> u64 {
        self.server.as_ref().unwrap().invite_requests()
    }
    pub async fn start(channel: &str) -> Self {
        Self::start_reaching(channel, hermetic_forge()).await
    }

    /// A Server reaching its Forge Hosts as `forge` says.
    pub async fn start_reaching(channel: &str, forge: ForgeAccess) -> Self {
        let state = tempfile::tempdir().expect("create the Server's state directory");
        let config_root = tempfile::tempdir().expect("create the Server's config root");
        let provider = Arc::new(Scripted::default());
        let server = spawn(
            &state,
            &config_root,
            channel,
            provider.clone(),
            forge.clone(),
        )
        .await;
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

    /// Has this Server Serve on loopback, at whatever port is free, and
    /// answers where.
    pub async fn serve(&self) -> std::net::SocketAddr {
        for mutation in [
            SettingMutation::ServingPort { value: Some(0) },
            SettingMutation::ServingBindAddress {
                value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            },
            SettingMutation::ServingEnabled { value: Some(true) },
        ] {
            self.user
                .mutate_setting(mutation)
                .await
                .expect("the Serving Setting is taken");
        }
        self.server
            .as_ref()
            .and_then(RunningServer::serving_address)
            .expect("the Server Serves")
    }

    /// Pairs this Server with `serving`, which it then knows as the Remote
    /// `name`, redeeming an Invite `serving` issued.
    pub async fn pair_with(&self, serving: &TestServer, name: &str) {
        let address = serving.serve().await;
        let invite = serving
            .user
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(address)]))
            .await
            .expect("an Invite is issued");
        let remote = self
            .user
            .redeem_invite(RedeemInviteRequest {
                invite: invite.invite,
                name: Some(name.to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .expect("the Pairing forms");
        assert_eq!(remote.name, name);
    }

    /// Begins a Session in `workspace` with the Prompt `text`, as the
    /// Server's own user would.
    pub async fn begin(&self, workspace: &Path, text: &str) -> SessionId {
        self.user
            .create_session(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: text.to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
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
                hermetic_forge(),
            )
            .await,
        );
    }
}

/// Forge access touching nothing of the machine the test runs on: no `gh`,
/// and no token from its environment.
pub fn hermetic_forge() -> ForgeAccess {
    ForgeAccess::default()
        .with_environment(std::iter::empty::<(&str, &str)>())
        .with_gh_program(std::env::temp_dir().join("shaman-runtime-tests-no-gh"))
}

async fn spawn(
    state: &tempfile::TempDir,
    config_root: &tempfile::TempDir,
    channel: &str,
    provider: Arc<Scripted>,
    forge: ForgeAccess,
) -> RunningServer {
    // It stands in the OS's temporary directory rather than this process's, which is the
    // developer's checkout: a relative path sent without a base is read there.
    let config = ServerConfig::new(state.path(), channel)
        .expect("configure the Server")
        .with_config_dir(config_root.path())
        .with_current_dir(std::env::temp_dir());
    let timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        ..ServerTimings::default()
    }
    .with_loopback_direct_ways()
    .without_scheduled_worktree_reclaim()
    .with_forge(forge);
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

    fn source(&self) -> shaman::protocol::ProviderSource {
        shaman::protocol::ProviderSource::Manual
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
    ) -> ProviderFuture<'_, ProviderQuestionnaireDelivery> {
        Box::pin(async { Ok(ProviderQuestionnaireDelivery::complete()) })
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
/// nothing, links it only counts, and an image's bytes as what it draws.
#[derive(Default)]
pub struct Supplied {
    links: Arc<Mutex<Vec<String>>>,
}

impl Client for Supplied {
    type Request = ();
    type Answer = ();
    type DrawnAt = ();
    type Drawable = Vec<u8>;

    fn carry_out(&mut self, (): (), _context: OwnRequestContext<'_, ()>) {}

    fn read_clipboard(
        &mut self,
        done: Box<dyn FnOnce(shaman_client_model::attachments::ClipboardRead) + Send>,
    ) {
        done(shaman_client_model::attachments::ClipboardRead::Empty);
    }

    fn open_link(&mut self, target: &str) {
        self.links.lock().unwrap().push(target.to_owned());
    }

    fn drawable(_at: &(), bytes: Vec<u8>) -> anyhow::Result<Vec<u8>> {
        Ok(bytes)
    }
}

pub type TestAsk = Ask<Supplied>;

/// What the test Client's thread holds: its model, and the listing of
/// Sessions it opens one from, as the desktop app's state would.
pub struct Held {
    pub model: ClientModel,
    pub listing: SessionListing,
    /// Every event the runtime handed the model's thread, by [`kind`],
    /// whether the model took it or refused it.
    pub handed: Vec<&'static str>,
    /// Every event the model took, by what kind it was, so a test can say
    /// what reached the model.
    pub taken: Vec<&'static str>,
    /// Whether the reader looks at something that moves of its own accord,
    /// which the runtime's tick answers.
    pub ticking: bool,
    /// How many ticks the model has been handed.
    pub ticks: usize,
    /// What of a stream the model could not take, and passed over.
    pub passed_over: Vec<String>,
    /// How many times the model said its Server answered as a new instance
    /// this Client did not ask for, as a Client would tell its reader in a
    /// Notice.
    pub restarts: usize,
    /// Every attach the runtime said failed, as it said why.
    pub attach_failures: Vec<shaman_client_model::session::AttachFailure>,
    /// The fetches of a Forge's images the Client waits on.
    pub awaited_media: HashSet<ForgeMediaRequest>,
    /// What each fetch of a Forge's image came to.
    pub media: Vec<(
        ForgeMediaRequest,
        Result<ForgeMediaBytes, ForgeMediaFailure>,
    )>,
    /// The one route every reply the model makes takes back to the runtime.
    replier: Replier<Supplied>,
}

impl Held {
    fn new(workspace: &Path, replier: Replier<Supplied>) -> Self {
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
            taken: Vec::new(),
            ticking: false,
            ticks: 0,
            passed_over: Vec::new(),
            restarts: 0,
            attach_failures: Vec::new(),
            awaited_media: HashSet::new(),
            media: Vec::new(),
            replier,
        }
    }

    /// Hands the runtime what the reader's act asks, on the route the
    /// model's every reply takes, with what is wanted kept. It is the only
    /// reply but an answer the test Client makes: a refusal is sent on its
    /// own and asks for nothing back.
    fn reply(&mut self, asks: Vec<TestAsk>) {
        let reply = Reply::asking(self.whereabouts(), asks).wanting(self.wants());
        let _ = self.replier.send(reply);
    }

    /// Takes one event the runtime handed over and answers it, or, where the
    /// model has replied since the runtime judged it still awaited, refuses
    /// it, to be judged again.
    fn answer(&mut self, handed: Handed<Supplied>) {
        self.handed.push(kind(&handed.event));
        let whereabouts = self.whereabouts();
        if let Some((ticket, event)) = self.replier.take(handed, whereabouts) {
            let reply = self.take(ticket, event);
            let _ = self.replier.send(reply);
        }
    }

    pub fn whereabouts(&self) -> Whereabouts {
        Whereabouts {
            landing_origin: self.model.landing_origin().clone(),
            session: self.model.open().reference().cloned(),
            held_posture: self.model.held_posture().cloned(),
        }
    }

    /// What the runtime is to keep as the model now stands.
    fn wants(&self) -> Wants {
        Wants {
            ticking: self.ticking,
            forge_media: self.awaited_media.clone(),
            visual_stills: Default::default(),
            visual_documents: Default::default(),
            visual_exports: Default::default(),
            ..Wants::default()
        }
    }

    /// Applies one event the runtime handed over with `ticket`, and answers
    /// what it came to.
    fn take(&mut self, ticket: Ticket, event: Event<Supplied>) -> Reply<Supplied> {
        let asks = match event {
            Event::Runtime(event) => self.take_runtime(event),
            Event::Thumbnail { .. } | Event::Own(()) => Vec::new(),
        };
        Reply::answering(ticket, self.whereabouts(), asks).wanting(self.wants())
    }

    fn take_runtime(&mut self, event: RuntimeEvent) -> Vec<TestAsk> {
        if let Some(kind) = taken_kind(&event) {
            self.taken.push(kind);
        }
        let event = match event {
            RuntimeEvent::SessionAttachFailed { ref failure, .. } => {
                self.attach_failures.push(failure.clone());
                event
            }
            RuntimeEvent::SessionStreamEnded => {
                return owed::after_stream_ended(&self.whereabouts())
                    .into_iter()
                    .collect();
            }
            RuntimeEvent::SessionsListed { request, sessions } => {
                self.listing.load(&request, sessions);
                return Vec::new();
            }
            RuntimeEvent::PairingFinished(_, id, result) => {
                self.model.finish_pairing(id, result.as_ref().as_ref());
                return vec![];
            }
            RuntimeEvent::InviteVerification(answer) => {
                self.model.receive_verification(answer);
                return vec![];
            }
            RuntimeEvent::Tick => {
                self.ticks += 1;
                RuntimeEvent::Tick
            }
            // What a Forge answered is the Integrations state's to take, and
            // whatever it asks next goes straight back out.
            RuntimeEvent::Forge(answer) => {
                self.model.integrations_mut().take_answer(answer);
                return self.forge_asks();
            }
            RuntimeEvent::ForgeMediaFetched { request, result } => {
                self.awaited_media.remove(&request);
                self.media.push((request, result));
                return Vec::new();
            }
            RuntimeEvent::VisualStillFetched { .. }
            | RuntimeEvent::VisualDocumentFetched { .. }
            | RuntimeEvent::VisualExportFetched { .. } => {
                return Vec::new();
            }
            RuntimeEvent::PullRequestStatuses(answer) => {
                self.model.pull_requests_mut().take_answer(*answer);
                return Vec::new();
            }
            // What a Server answered the Issues browser is its to take, on the
            // same terms.
            RuntimeEvent::Issues(answer) => {
                self.model.issues_mut().take_answer(*answer);
                return self.issues_asks();
            }
            RuntimeEvent::Work(answer) => {
                self.model.take_work_answer(*answer);
                return self.work_asks();
            }
            // The Server's own Session catalog rides on its lifecycle stream, and keeps the listing true.
            RuntimeEvent::Lifecycle(event) => {
                self.listing
                    .take_catalog_event(&shaman::protocol::Origin::Local, &event);
                RuntimeEvent::Lifecycle(event)
            }
            event => event,
        };
        let lifecycle = matches!(event, RuntimeEvent::Lifecycle(_));
        let stream = matches!(event, RuntimeEvent::Session(_));
        let Ok(event) = taking::model_event(event, Instant::now()) else {
            return Vec::new();
        };
        let applied = match self.model.apply(event) {
            Ok(applied) => applied,
            // A stream's change the model cannot take is the model's to pass over, as a stream that runs on past a
            // Session left may send one: what it was is kept to read, and nothing asked.
            Err(refused) if stream => {
                self.passed_over.push(format!("{refused:?}"));
                return Vec::new();
            }
            Err(refused) => panic!("the event lands: {refused:?}"),
        };
        if applied.lifecycle
            == Some(shaman_client_model::connection::Lifecycle::Replaced { asked: false })
        {
            self.restarts += 1;
        }
        let mut asks = owed::owed(applied);
        if lifecycle {
            asks.extend(owed::after_lifecycle(&self.whereabouts()));
        }
        asks
    }

    fn apply(&mut self, event: ClientEvent) -> Applied {
        self.model.apply(event).expect("the event lands")
    }

    /// Does `act` to the Integrations state, as a reader on Settings →
    /// Integrations would, asking what it queued.
    pub fn integrations(
        &mut self,
        act: impl FnOnce(&mut shaman_client_model::integrations::IntegrationsSettings),
    ) -> Vec<TestAsk> {
        act(self.model.integrations_mut());
        self.forge_asks()
    }

    /// Asks for `url`'s image through this machine's Server, as `request`.
    pub fn fetch_media(&mut self, request: ForgeMediaRequest, url: &str) -> Vec<TestAsk> {
        self.awaited_media.insert(request);
        vec![Ask::Runtime(RuntimeRequest::FetchForgeMedia {
            request,
            media: ForgeMedia {
                origin: Origin::Local,
                url: url.to_owned(),
                repo: None,
            },
        })]
    }

    /// Does `act` to the Issues browser, as a reader in it would, asking what
    /// it queued.
    pub fn issues(
        &mut self,
        act: impl FnOnce(&mut shaman_client_model::issues::IssuesBrowser),
    ) -> Vec<TestAsk> {
        act(self.model.issues_mut());
        self.issues_asks()
    }

    /// Does `act` to the work on pull requests, as a reader of it would,
    /// asking what it queued.
    pub fn work(
        &mut self,
        act: impl FnOnce(&mut shaman_client_model::client::ClientModel),
    ) -> Vec<TestAsk> {
        act(&mut self.model);
        self.work_asks()
    }

    /// Draws what the git action set out, or one that stopped, would do, and
    /// presses for it once its reader has had the time to read that.
    pub fn confirm_git_action(&mut self) -> Vec<TestAsk> {
        use shaman_client_model::pull_request_work::CONFIRMS_AFTER_MS;
        let now = self.model.work().now();
        let plan = self.model.work().action_plan().expect("it may be begun");
        self.model.work_mut().note_plan_shown(plan, now);
        self.model.settle_work(shaman::protocol::SessionTimestamp(
            now.0 + CONFIRMS_AFTER_MS,
        ));
        self.work(|model| {
            model.work_mut().activate_actions();
        })
    }

    fn work_asks(&mut self) -> Vec<TestAsk> {
        let now = self.model.work().now().0.max(1_000_000);
        self.model
            .settle_work(shaman::protocol::SessionTimestamp(now));
        self.model
            .take_work_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Work(Box::new(ask))))
            .collect()
    }

    fn issues_asks(&mut self) -> Vec<TestAsk> {
        self.model
            .issues_mut()
            .take_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Issues(ask)))
            .chain(
                self.model
                    .take_pull_request_asks()
                    .into_iter()
                    .map(|ask| Ask::Runtime(RuntimeRequest::PullRequestStatuses(ask))),
            )
            .collect()
    }

    fn forge_asks(&mut self) -> Vec<TestAsk> {
        self.model
            .integrations_mut()
            .take_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Forge(ask)))
            .collect()
    }

    /// Asks for the Sessions listed.
    pub fn list(&mut self) -> Vec<TestAsk> {
        vec![Ask::Runtime(RuntimeRequest::ListSessions(
            self.listing.refresh_origin(shaman_protocol::Origin::Local),
        ))]
    }

    /// Opens the Session the listing holds as `session`, as a reader
    /// choosing its row would.
    pub fn open(&mut self, session: SessionId) -> Vec<TestAsk> {
        let reference = self
            .listing
            .sessions_for(&shaman_protocol::Origin::Local)
            .iter()
            .find(|listed| listed.reference().session_id == session)
            .expect("the Session is listed")
            .reference()
            .clone();
        self.open_reference(reference)
    }

    /// Opens the Session `reference` names, listed or not, as a reader
    /// following a link to it would.
    pub fn open_reference(
        &mut self,
        reference: shaman::protocol::SessionReference,
    ) -> Vec<TestAsk> {
        let mut asks = owed::owed(self.apply(ClientEvent::Reader(ReaderAct::OpenSession(
            reference.clone(),
            Instant::now(),
        ))));
        asks.push(owed::opening(reference));
        asks
    }

    /// Settles the Session the listing holds as `session`, or unsettles it, as
    /// a reader choosing that from its row's menu would.
    pub fn settle(&mut self, session: SessionId, settled: bool) -> Vec<TestAsk> {
        let session = self
            .listing
            .sessions_for(&shaman_protocol::Origin::Local)
            .iter()
            .find(|listed| listed.reference().session_id == session)
            .expect("the Session is listed")
            .reference()
            .clone();
        owed::owed(self.apply(ClientEvent::Reader(ReaderAct::Settle { session, settled })))
    }

    /// Leaves the Session open for the Landing, as a reader beginning a new
    /// Session would.
    pub fn leave(&mut self) -> Vec<TestAsk> {
        owed::owed(self.apply(ClientEvent::Reader(ReaderAct::Command(
            shaman_client_model::entrance::SemanticSessionCommand::on_view(
                shaman_client_model::commands::SemanticCommandId::SessionNew,
            ),
        ))))
    }

    /// Moves the Landing to `origin`, following no Remote's catalog.
    pub fn move_landing(&mut self, origin: shaman::protocol::Origin) -> Vec<TestAsk> {
        let mut asks = owed::owed(self.apply(ClientEvent::Reader(ReaderAct::MoveLanding(origin))));
        asks.push(owed::moving_landing(Default::default()));
        asks
    }

    /// Writes `text` into the draft in view and submits it, as a reader
    /// would, from a Landing standing in `workspace`.
    pub fn submit(&mut self, text: &str, workspace: &Path) -> Vec<TestAsk> {
        let key = self.model.draft_in_view();
        let draft = self.model.drafts_mut().draft_mut(key);
        let end = draft.text().len();
        draft.replace(end..end, text).expect("the end is a span");
        owed::owed(self.apply(ClientEvent::Reader(ReaderAct::Submit {
            delivery: shaman::protocol::PromptDelivery::Steer,
            landing: shaman_client_model::submission::LandingPlace {
                execution_directory: Some(workspace.to_owned()),
                execution_status: shaman::protocol::ExecutionDirectoryStatus::Available,
                new_worktree: None,
                held: None,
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

/// What reaches the test Client's thread.
enum ToModel {
    Event(Box<Handed<Supplied>>),
    Do(Box<dyn FnOnce(&mut Held) + Send>),
}

/// What kind of event the model took, as a test says what reached it.
fn taken_kind(event: &RuntimeEvent) -> Option<&'static str> {
    Some(match event {
        RuntimeEvent::Lifecycle(_) => "lifecycle",
        RuntimeEvent::Catalog { .. } | RuntimeEvent::SessionStreamFailed { .. } => "catalog",
        RuntimeEvent::Session(_) => "session",
        RuntimeEvent::SessionStreamEnded => "session ended",
        RuntimeEvent::SessionAttached { .. } => "attached",
        RuntimeEvent::SessionAttachFailed { .. } => "attach failed",
        RuntimeEvent::SessionCreated(_) => "created",
        RuntimeEvent::PromptAdmitted { .. } => "admitted",
        RuntimeEvent::SessionsListed { .. } => "listed",
        RuntimeEvent::Tick => "tick",
        _ => return None,
    })
}

/// What kind of event the runtime handed over, as a test waits on it.
fn kind(event: &Event<Supplied>) -> &'static str {
    match event {
        Event::Runtime(RuntimeEvent::SessionCreated(_)) => "created",
        Event::Runtime(RuntimeEvent::SessionAttached { .. }) => "attached",
        Event::Runtime(RuntimeEvent::Session(_)) => "session",
        Event::Runtime(RuntimeEvent::SessionsListed { .. }) => "listed",
        Event::Runtime(RuntimeEvent::Tick) => "tick",
        Event::Runtime(_) => "runtime",
        Event::Thumbnail { .. } => "thumbnail",
        Event::Own(()) => "own",
    }
}

/// An act the reader makes just ahead of the next event of its kind.
type Ahead = Arc<
    Mutex<
        Option<(
            &'static str,
            Box<dyn FnOnce(&mut Held) -> Vec<TestAsk> + Send>,
        )>,
    >,
>;

/// A Client that is neither the TUI nor the desktop app: its model lives on
/// a thread of its own, the runtime runs on the test's tokio runtime, and
/// the two meet only by what crosses between them, as they would in the
/// desktop app. Each event crosses to the model's thread, and every reply
/// the model makes, to an event or for what the reader did, crosses back on
/// one route in the order it made them.
pub struct TestClient {
    to_model: std::sync::mpsc::Sender<ToModel>,
    ahead: Ahead,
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
        let (to_model, messages) = std::sync::mpsc::channel::<ToModel>();
        let (replier, replies) = shaman_client_runtime::replies::<Supplied>();
        let model_thread = std::thread::spawn(move || {
            let mut held = Held::new(&workspace, replier);
            while let Ok(message) = messages.recv() {
                match message {
                    ToModel::Event(handed) => held.answer(*handed),
                    ToModel::Do(act) => act(&mut held),
                }
            }
        });
        let ahead = Ahead::default();
        let runtime = Runtime::new(
            managed,
            Supplied::default(),
            Whereabouts::default(),
            timings,
        );
        let hand = {
            let to_model = to_model.clone();
            let ahead = ahead.clone();
            move |handed: Handed<Supplied>| {
                let act = ahead
                    .lock()
                    .unwrap()
                    .take_if(|(ahead, _)| *ahead == kind(&handed.event));
                if let Some((_, act)) = act {
                    let _ = to_model.send(ToModel::Do(Box::new(move |held| {
                        let asks = act(held);
                        held.reply(asks);
                    })));
                }
                to_model.send(ToModel::Event(Box::new(handed))).is_ok()
            }
        };
        let running = tokio::spawn(runtime.run(hand, replies));
        Self {
            to_model,
            ahead,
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
            .send(ToModel::Do(Box::new(move |held| {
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
        let (done, acted) = oneshot::channel();
        self.to_model
            .send(ToModel::Do(Box::new(move |held| {
                let asks = act(held);
                held.reply(asks);
                let _ = done.send(());
            })))
            .expect("the model's thread runs");
        acted.await.expect("the model's thread acts");
    }

    /// Has the reader do `act` just as the runtime hands over the next event
    /// of `kind`, before the model's thread takes that event: the act's
    /// reply is made first, standing where the reader stood before it.
    pub fn act_ahead_of(
        &self,
        kind: &'static str,
        act: impl FnOnce(&mut Held) -> Vec<TestAsk> + Send + 'static,
    ) {
        *self.ahead.lock().unwrap() = Some((kind, Box::new(act)));
    }

    /// Ends the run: the runtime stops, and the model's thread with it.
    pub async fn stop(mut self) {
        self.act(|_| vec![Ask::Exit]).await;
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
