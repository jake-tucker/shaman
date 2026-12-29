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
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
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
        ProviderModelDiscovery, ProviderPostureApplication, ProviderQuestionnaireDelivery,
        ProviderRuntime, ProviderSession, ProviderSessionConnection, ProviderSessionRequest,
        ProviderSteerInput, ProviderSubagentId, ProviderTurnInput,
    },
    server::{self, RunningServer, ServerConfig, ServerTimings},
};
use shaman_client_runtime::RuntimeTimings;
use tokio::sync::mpsc as tokio_mpsc;

use crate::start::{ServerStart, StartConfig, StartEvent};
use crate::testing::{Opening, find, land, press, text_of};
use crate::whole_window::STOPPED;
use crate::window::Window;

mod access;
mod issues;
mod pull_requests;
mod relays;
mod updates;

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
    _data_dir: tempfile::TempDir,
    /// The Server's own data directory, its Channel's beneath the one it was given.
    data: PathBuf,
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
        let data_dir = tempfile::tempdir().expect("the Server's data directory");
        TestServer::start_in(state, config_root, data_dir, channel).await
    }

    async fn start_unonboarded(channel: &'static str) -> TestServer {
        let state = tempfile::tempdir().expect("the Server's state directory");
        let config_root = tempfile::tempdir().expect("the Server's config root");
        let data_dir = tempfile::tempdir().expect("the Server's data directory");
        TestServer::start_with_provider(
            (state, config_root, data_dir),
            channel,
            Arc::new(Scripted::claude()),
            false,
            |_, _| {},
            None,
        )
        .await
    }

    async fn start_claude(channel: &'static str) -> TestServer {
        let state = tempfile::tempdir().expect("the Server's state directory");
        let config_root = tempfile::tempdir().expect("the Server's config root");
        let data_dir = tempfile::tempdir().expect("the Server's data directory");
        TestServer::start_with_provider(
            (state, config_root, data_dir),
            channel,
            Arc::new(Scripted::claude()),
            true,
            |_, _| {},
            None,
        )
        .await
    }

    async fn start_in(
        state: tempfile::TempDir,
        config_root: tempfile::TempDir,
        data_dir: tempfile::TempDir,
        channel: &'static str,
    ) -> TestServer {
        TestServer::start_with_provider(
            (state, config_root, data_dir),
            channel,
            Arc::new(Scripted::default()),
            true,
            |_, _| {},
            None,
        )
        .await
    }

    /// A Server of `channel` in its state directory, config root and data directory, its timings as `adjust` leaves
    /// them, handed the Server's own data directory before it starts, whose own user carries `carried` where given.
    async fn start_with_provider(
        (state, config_root, data_dir): (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir),
        channel: &'static str,
        provider: Arc<Scripted>,
        onboard: bool,
        adjust: impl FnOnce(&Path, &mut ServerTimings),
        carried: Option<&Path>,
    ) -> TestServer {
        // It stands in the OS's temporary directory rather than this process's, which is the
        // developer's checkout: the window's Landing, given no base, is resolved there.
        let config = ServerConfig::new(state.path(), channel)
            .expect("a Channel")
            .with_config_dir(config_root.path())
            .with_data_dir(data_dir.path())
            .with_current_dir(std::env::temp_dir());
        let mut timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            ..ServerTimings::default()
        }
        .with_loopback_direct_ways()
        .without_scheduled_worktree_reclaim();
        let data = config.data_dir().to_owned();
        adjust(&data, &mut timings);
        let server = server::spawn_with_provider_and_timings(config, provider.clone(), timings)
            .await
            .expect("spawn the Server");
        let mut user_config = client_config(&state, &config_root, channel);
        if let Some(carried) = carried {
            user_config = user_config.with_server_executable(carried);
        }
        let user = ManagedClient::connect(user_config)
            .await
            .expect("attach the Server's own user");
        if onboard {
            let enable = match provider.provider_name {
                "claude" => {
                    shaman::protocol::SettingMutation::ProviderClaudeEnabled { value: Some(true) }
                }
                "copilot" => {
                    shaman::protocol::SettingMutation::ProviderCopilotEnabled { value: Some(true) }
                }
                "codex" => {
                    shaman::protocol::SettingMutation::ProviderCodexEnabled { value: Some(true) }
                }
                other => shaman::protocol::SettingMutation::ProviderAcp {
                    provider: ProviderId::new(other),
                    pin: shaman::protocol::AcpProviderPin::Enabled(Some(true)),
                },
            };
            user.administration()
                .mutate_setting(enable)
                .await
                .expect("enable scripted provider");
            user.mark_onboarded()
                .await
                .expect("mark test Server onboarded");
        }
        TestServer {
            user,
            state,
            config_root,
            _data_dir: data_dir,
            data,
            channel,
            server,
            provider,
        }
    }

    /// A Server whose updater is handed `updates`, `prepare` handed its data directory before it starts.
    async fn start_updating(
        channel: &'static str,
        updates: shaman::updater::UpdaterAccess,
        prepare: impl FnOnce(&Path),
    ) -> TestServer {
        TestServer::start_with_provider(
            (
                tempfile::tempdir().expect("the Server's state directory"),
                tempfile::tempdir().expect("the Server's config root"),
                tempfile::tempdir().expect("the Server's data directory"),
            ),
            channel,
            Arc::new(Scripted::default()),
            true,
            |data, timings| {
                prepare(data);
                timings.updates = updates;
            },
            None,
        )
        .await
    }

    /// A Server started in the place of one [stopped for replacement](Self::stop_for_replacement) on the same
    /// Channel, saying it is the build `build`, as one an update moved to, whose `shaman` is `carried`: the Server's
    /// own user carries it too.
    async fn start_as_build(
        (state, config_root, data_dir, channel): (
            tempfile::TempDir,
            tempfile::TempDir,
            tempfile::TempDir,
            &'static str,
        ),
        build: String,
        carried: &Path,
    ) -> TestServer {
        TestServer::start_with_provider(
            (state, config_root, data_dir),
            channel,
            Arc::new(Scripted::default()),
            true,
            |_, timings| timings.build_identity = Some(build),
            Some(carried),
        )
        .await
    }

    /// Enables Serving on loopback with an OS-chosen port, returning the address a Peer dials.
    async fn enable_serving(&self) -> std::net::SocketAddr {
        use shaman::protocol::SettingMutation;
        self.user
            .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
            .await
            .expect("request an ephemeral Serving port");
        self.user
            .mutate_setting(SettingMutation::ServingBindAddress {
                value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            })
            .await
            .expect("bind Serving to loopback");
        self.user
            .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
            .await
            .expect("turn Serving on");
        self.server
            .serving_address()
            .expect("Serving listener is ready")
    }

    /// Pairs this Server with `serving` under `name`, as a user pairing from a TUI would.
    async fn pair_with(
        &self,
        name: &str,
        serving: &TestServer,
        serving_address: std::net::SocketAddr,
    ) {
        self.pair_with_choice(name, serving, serving_address, false)
            .await;
    }

    async fn pair_with_choice(
        &self,
        name: &str,
        serving: &TestServer,
        serving_address: std::net::SocketAddr,
        pair_back: bool,
    ) {
        use shaman::protocol::{IssueInviteRequest, PeerGrantPreset, RedeemInviteRequest, Way};
        let invite = serving
            .user
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(serving_address)])
                    .granting(PeerGrantPreset::Full.grant()),
            )
            .await
            .expect("issue Invite from serving Server");
        let admin = self.user.administration();
        let ways = vec![Way::Direct(serving_address)];
        let review = admin
            .verify_invite(shaman::protocol::PrepareInviteRequest {
                invite: invite.invite.clone(),
                ways: ways.clone(),
            })
            .await
            .expect("verify invite");
        admin
            .accept_review(
                review.reference,
                RedeemInviteRequest::unreviewed(
                    invite.invite,
                    Some(name.to_owned()),
                    ways,
                    pair_back,
                ),
            )
            .await
            .expect("confirm pairing");
        assert!(matches!(
            admin.confirmation_status(review.reference).await.unwrap(),
            shaman::protocol::InviteCompletion::Saved(_)
        ));
    }

    /// What the window's start reaches this Server with.
    fn client_config(&self) -> ManagedClientConfig {
        client_config(&self.state, &self.config_root, self.channel)
    }

    /// Begins a Session in `workspace` with the Prompt `text`, as the Server's own user would.
    pub(crate) async fn begin(&self, workspace: &Path, text: &str) -> SessionId {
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

    /// The Prompts each Turn has begun with so far.
    fn prompts(&self) -> Vec<String> {
        self.provider.prompts.lock().unwrap().clone()
    }

    /// The Approval Decisions delivered to the scripted Provider so far.
    fn decisions(&self) -> Vec<(ApprovalId, Decision)> {
        self.provider.decisions.lock().unwrap().clone()
    }

    /// The Approval Postures passed to `ProviderRuntime::start_session` so far.
    fn started_postures(&self) -> Vec<Option<ApprovalPosture>> {
        self.provider.started_postures.lock().unwrap().clone()
    }

    /// Configures whether the scripted Provider refuses steer attempts.
    fn set_refuse_steers(&self, refuse: bool) {
        self.provider.refuse_steers.store(refuse, Ordering::Relaxed);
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

    /// Stops this Server as a replacement (not a Manual stop) and returns its directories so a second Server can
    /// start on the exact same Channel and SQLite database.
    async fn stop_for_replacement(
        self,
    ) -> (
        tempfile::TempDir,
        tempfile::TempDir,
        tempfile::TempDir,
        &'static str,
    ) {
        let descriptor = self.server.descriptor().clone();
        let stopping = shaman::managed_client::loopback_http_client()
            .post(format!("{}/v1/server/stop", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&ServerShutdown {
                instance_id: descriptor.identity.instance_id,
                reason: ShutdownReason::Replacement,
            })
            .send()
            .await
            .expect("ask the Server to stop for replacement");
        assert!(stopping.status().is_success(), "{}", stopping.status());
        let TestServer {
            state,
            config_root,
            _data_dir: data_dir,
            channel,
            server,
            user,
            ..
        } = self;
        drop(user);
        // Wait until the stopped Server has removed its descriptor and released the Channel.
        let config = client_config(&state, &config_root, channel);
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            if !state.path().join(channel).join("runtime.json").exists()
                && !matches!(
                    shaman::managed_client::server_status(&config).await,
                    Ok(shaman::managed_client::ServerStatus::Ready(_)
                        | shaman::managed_client::ServerStatus::Starting(_))
                )
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "stopped Server did not release Channel"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(server);
        (state, config_root, data_dir, channel)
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
struct Scripted {
    provider_name: &'static str,
    display: &'static str,
    models: Vec<shaman::protocol::ModelDescriptor>,
    scripts: Arc<Mutex<Vec<Script>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<Vec<(ApprovalId, Decision)>>>,
    started_postures: Arc<Mutex<Vec<Option<ApprovalPosture>>>>,
    refuse_steers: Arc<AtomicBool>,
    /// Whether it answers what Skills it offers, none of them, rather than refusing to say.
    offers_skills: bool,
}

impl Default for Scripted {
    fn default() -> Self {
        Self {
            provider_name: "none",
            display: "none",
            models: Vec::new(),
            scripts: Arc::new(Mutex::new(Vec::new())),
            prompts: Arc::new(Mutex::new(Vec::new())),
            decisions: Arc::new(Mutex::new(Vec::new())),
            started_postures: Arc::new(Mutex::new(Vec::new())),
            refuse_steers: Arc::new(AtomicBool::new(false)),
            offers_skills: false,
        }
    }
}

impl Scripted {
    fn claude() -> Self {
        Self {
            provider_name: "claude",
            display: "Claude",
            models: vec![shaman::protocol::ModelDescriptor {
                provider: ProviderId::new("claude"),
                id: ModelId::new("claude-sonnet-4-6"),
                display_name: "Sonnet 4.6".to_owned(),
                description: "Scripted Claude model".to_owned(),
                is_default: true,
                availability: shaman::protocol::ModelAvailability::Available,
                options: Vec::new(),
                details: shaman::protocol::ModelDetails::default(),
            }],
            ..Self::default()
        }
    }
}

impl ProviderRuntime for Scripted {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new(self.provider_name)
    }

    fn display_name(&self) -> &str {
        self.display
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        let models = self.models.clone();
        Box::pin(async move {
            if models.is_empty() {
                Err(ProviderError::new("Model discovery is unavailable."))
            } else {
                Ok(ProviderModelDiscovery::new(models))
            }
        })
    }

    fn skill_catalog(&self, workspace: &Path) -> ProviderFuture<'_, SkillCatalog> {
        let offers = self.offers_skills;
        let provider = self.provider_id();
        let execution_directory = ExecutionDirectory {
            path: workspace.to_owned(),
        };
        Box::pin(async move {
            if offers {
                Ok(SkillCatalog {
                    provider,
                    execution_directory,
                    skills: Vec::new(),
                    capabilities: shaman::protocol::SkillCatalogCapabilities {
                        max_distinct_invocations: None,
                        supported_deliveries: Vec::new(),
                    },
                    status: shaman::protocol::SkillCatalogStatus::Fresh { warning: None },
                })
            } else {
                Err(ProviderError::new("No Skills are offered."))
            }
        })
    }

    fn start_session(
        &self,
        request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        let provider_name = self.provider_name;
        let model_id = self
            .models
            .first()
            .map_or_else(|| "scripted".to_owned(), |m| m.id.as_str().to_owned());
        let scripts = self.scripts.clone();
        let prompts = self.prompts.clone();
        let decisions = self.decisions.clone();
        let started_postures = self.started_postures.clone();
        let refuse_steers = self.refuse_steers.clone();
        Box::pin(async move {
            started_postures
                .lock()
                .unwrap()
                .push(request.approval_posture);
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
                        provider: ProviderId::new(provider_name),
                        model: ModelId::new(model_id),
                        options: Vec::new(),
                    },
                },
                None,
                Arc::new(ScriptedSession {
                    script,
                    prompts,
                    decisions,
                    refuse_steers,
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
    refuse_steers: Arc<AtomicBool>,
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
        let refuse = self.refuse_steers.load(Ordering::Relaxed);
        Box::pin(async move {
            if refuse {
                Err(ProviderError::new("turn cannot take a steer right now"))
            } else {
                Ok(())
            }
        })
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
    recorded: crate::os::Recorded,
    landed: mpsc::Receiver<StartEvent>,
    _start: ServerStart,
}

impl Served {
    fn on(server: &TestServer) -> Served {
        Self::from_opened(server, Opening::new().on(server.channel).open())
    }

    fn on_with_grace(server: &TestServer, reconnect_grace: Duration) -> Served {
        Self::from_opened_with_grace(
            server,
            Opening::new().on(server.channel).open(),
            reconnect_grace,
        )
    }

    fn on_with_poster(
        server: &TestServer,
        poster: Arc<crate::notifications::NotificationPoster>,
        recorded: crate::os::RecordedNotifications,
    ) -> Served {
        Self::from_opened(
            server,
            Opening::new()
                .on(server.channel)
                .with_poster(poster, recorded)
                .open(),
        )
    }

    fn from_opened(server: &TestServer, opened: crate::testing::Opened) -> Served {
        Self::from_opened_with_grace(server, opened, Duration::from_millis(5))
    }

    fn from_opened_with_grace(
        server: &TestServer,
        opened: crate::testing::Opened,
        reconnect_grace: Duration,
    ) -> Served {
        Self::carrying(
            server,
            opened,
            reconnect_grace,
            std::env::current_exe().expect("this executable"),
        )
    }

    /// A window on `server` whose start carries the `shaman` at `carried`.
    fn carrying(
        server: &TestServer,
        opened: crate::testing::Opened,
        reconnect_grace: Duration,
        carried: PathBuf,
    ) -> Served {
        let (to_window, landed) = mpsc::channel();
        let to_window = Mutex::new(to_window);
        let config = StartConfig::new(server.client_config(), carried)
            .with_journal_poll(Duration::from_millis(10))
            .with_runtime_timings(RuntimeTimings {
                reconnect_grace,
                unreachable_after: reconnect_grace.saturating_mul(3),
                tick: Duration::from_millis(5),
                ..RuntimeTimings::default()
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
            recorded: opened.recorded,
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
        let Served {
            rt,
            recorded: _,
            landed,
            _start,
        } = self;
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
        .worker_threads(2)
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
            stand_in(window, directory);
        }
    });
    served.until(
        "the Landing's place is resolved",
        stands_where_it_was_launched,
    );
    // Its Server may say so before its Settings have come, which the window draws nothing without.
    served.until("the Landing is drawn", |rt| {
        find(rt, "reading-workspace-text")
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
    assert_eq!(
        text_of(&served.rt, "band-title"),
        shaman_client_model::header::INITIALISING_TITLE
    );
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
    served.until("the Sidebar lists its row with its settled title", |rt| {
        find(rt, &row).filter(|element| {
            element
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("Begin from the Landing"))
        })
    });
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

/// A window opened from the operating system stands nowhere of its own, so it opens where work last was: its Server
/// names the Workspace a Session last changed in, and the Landing stands there rather than in its user's home.
#[test]
fn the_window_opens_in_the_workspace_most_recently_worked_in_on_its_server() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-opens-recent"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let directory = workspace(&holder);
    tokio.block_on(server.begin(&directory, "Begin here"));
    let mut served = Served::on(&server);
    served.until("the window is told where it opens", |rt| {
        (!rt.state.model.landing_is_being_found()).then_some(())
    });
    // Its Server may say so before its Settings have come, which the window draws nothing without.
    served.until("the Landing is drawn", |rt| {
        find(rt, "reading-workspace-text")
    });
    let named = text_of(&served.rt, "reading-workspace-text");
    assert!(
        named.ends_with("scripted"),
        "the Workspace worked in last, by its presented root: {named}"
    );
    assert_eq!(
        served.rt.state.model.landing().execution_directory(),
        Some(
            shaman::paths::canonical(&directory)
                .expect("read the Workspace canonically")
                .as_path()
        )
    );
    served.close();
    drop(server);
}

/// The machine and the Workspace a reader chooses on the Landing are where the next window opens, this machine's Server
/// started again meanwhile; a window open as they choose stays where it stands.
#[test]
fn the_next_window_opens_where_a_reader_last_chose_to_work_and_one_already_open_stays() {
    use shaman::protocol::Origin;

    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-remembers-local"));
    let remote = tokio.block_on(TestServer::start("desktop-remembers-remote"));
    let address = tokio.block_on(remote.enable_serving());
    tokio.block_on(local.pair_with("studio", &remote, address));
    let studio = Origin::Remote("studio".to_owned());
    let holder = tempfile::tempdir().expect("a directory for the Workspaces");
    let [here, chosen, latest] = ["here", "chosen", "latest"].map(|name| {
        let directory = holder.path().join(name);
        std::fs::create_dir_all(&directory).expect("make a Workspace");
        shaman::paths::canonical(&directory).expect("read the Workspace canonically")
    });
    tokio.block_on(local.begin(&here, "Work here"));
    tokio.block_on(remote.begin(&chosen, "Work there"));
    tokio.block_on(remote.begin(&latest, "Work there last"));

    let stands_in = |served: &mut Served, origin: &Origin, directory: &Path| {
        served.until(&format!("the Landing stands in {directory:?}"), |rt| {
            let model = &rt.state.model;
            (model.landing_origin() == origin
                && !model.landing_is_being_found()
                && model.landing().execution_directory() == Some(directory))
            .then_some(())
        });
    };
    let mut choosing = Served::on(&local);
    let mut bystander = Served::on(&local);
    for served in [&mut choosing, &mut bystander] {
        stands_in(served, &Origin::Local, &here);
        served.until("studio may be chosen", |rt| find(rt, "reading-machine"));
    }

    press(&mut choosing.rt, "reading-machine");
    choosing.until("the machines are listed", |rt| {
        find(rt, "machine-remote-studio")
    });
    press(&mut choosing.rt, "machine-remote-studio");
    stands_in(&mut choosing, &studio, &latest);
    press(&mut choosing.rt, "reading-workspace");
    let row = choosing.until("its Workspaces are listed", |rt| {
        (0..4)
            .map(|index| format!("workspace-picker-row-{index}"))
            .find(|row| {
                find(rt, row).is_some()
                    && crate::testing::within(rt, row)
                        .iter()
                        .any(|part| part.text.as_deref() == Some("chosen"))
            })
    });
    press(&mut choosing.rt, &row);
    stands_in(&mut choosing, &studio, &chosen);
    choosing.close();

    stands_in(&mut bystander, &Origin::Local, &here);
    bystander.close();

    let (state, config_root, data_dir, channel) = tokio.block_on(local.stop_for_replacement());
    let local = tokio.block_on(TestServer::start_in(state, config_root, data_dir, channel));
    let mut next = Served::on(&local);
    stands_in(&mut next, &studio, &chosen);
    next.close();
    drop(local);
    drop(remote);
}

/// Stands the Landing in `directory`, as a Client launched there would, its Server asked what stands there.
fn stand_in(window: &mut Window, directory: PathBuf) {
    *window.model.landing_mut() = shaman_client_model::landing::Landing::at(directory);
    window.model.find_where_it_launched();
    window.reply(Vec::new());
}

fn stands_where_it_was_launched(rt: &Runtime<Window>) -> Option<()> {
    rt.state
        .model
        .landing()
        .resolved_checkout(&shaman_protocol::Origin::Local)
        .map(|_| ())
}

/// A window attached to `server`, its Landing standing in a Workspace of its own, resolved; answers the window and the
/// directory that holds the Workspace.
fn on_its_landing(server: &TestServer) -> (Served, tempfile::TempDir) {
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let directory = workspace(&holder);
    let mut served = Served::on(server);
    served.rt.update(move |window, _| {
        stand_in(window, directory);
    });
    served.until(
        "the Landing's place is resolved",
        stands_where_it_was_launched,
    );
    (served, holder)
}

/// The reader writes `said` on the Landing and sends it with Return.
fn sends_first_prompt(served: &mut Served, said: &str) {
    // Its Server may say where the Landing stands before its Settings have come, which the window draws nothing without.
    served.until("the Landing is drawn", |rt| find(rt, "composer"));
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
    served.until("the Provider starts", |_| server.script());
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

#[test]
fn two_servers_in_process_list_and_open_a_remotes_session_live() {
    use shaman::protocol::Origin;

    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-two-server-local"));
    let remote = tokio.block_on(TestServer::start("desktop-two-server-remote"));
    let serving_address = tokio.block_on(remote.enable_serving());

    let local_holder = tempfile::tempdir().expect("a directory for the local Workspace");
    let remote_holder = tempfile::tempdir().expect("a directory for the remote Workspace");
    let local_session = tokio.block_on(local.begin(&workspace(&local_holder), "Work on local"));
    let remote_session =
        tokio.block_on(remote.begin(&workspace(&remote_holder), "Work on remote studio"));

    let mut served = Served::on(&local);
    let local_row = crate::sessions::key_of(&SessionReference::new(Origin::Local, local_session));
    served.until("the local Session is listed", |rt| find(rt, &local_row));

    // Pair the two Servers from another Client (as a TUI would) with no relaunch of the desktop window.
    tokio.block_on(local.pair_with("studio", &remote, serving_address));
    let studio = Origin::Remote("studio".to_owned());
    served.until("the newly paired Remote reaches the window", |rt| {
        rt.state.model.remotes().named("studio").map(|_| ())
    });

    // Narrow the Sidebar to studio, which turns nothing.
    press(&mut served.rt, "sidebar-scope");
    served.until("studio stands in the selector", |rt| {
        find(rt, "scope-remote-studio")
    });
    press(&mut served.rt, "scope-remote-studio");
    assert_eq!(text_of(&served.rt, "sidebar-scope-label"), "studio");
    assert_eq!(served.rt.state.model.landing_origin(), &Origin::Local);

    // The Remote's Session is listed and opening it reads it live through this machine's Server.
    let remote_row =
        crate::sessions::key_of(&SessionReference::new(studio.clone(), remote_session));
    served.until("the Remote's Session is listed", |rt| find(rt, &remote_row));
    press(&mut served.rt, &remote_row);
    let asked = served.until("the Remote's Session opens", |rt| {
        rt.state.model.open().snapshot()?;
        row_saying(rt, "Work on remote studio")
    });
    assert_eq!(
        row_text(&served.rt, &asked).as_deref(),
        Some("Work on remote studio")
    );
    assert_eq!(
        text_of(&served.rt, "band-remote"),
        "studio",
        "the open Session's header names its Remote"
    );

    // Live work streams from the Remote's Provider through this machine's Server into the desktop Transcript.
    let remote_script = served.until("the Remote Provider starts", |_| remote.script());
    say(
        &remote_script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Answered live from studio.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );
    served.until("the Remote's answer streams into the Transcript", |rt| {
        let row = row_saying(rt, "Answered live from studio.")?;
        row_text(rt, &row)
    });

    // Sending a follow-up Prompt reaches the Remote's Provider.
    press(&mut served.rt, "composer");
    served.rt.key(KeyEvent {
        key: Key::Text("Follow up on studio".to_owned()),
        mods: Mods::default(),
    });
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.until("the follow-up Prompt reaches the Remote Provider", |_| {
        (remote.prompts().len() == 2).then_some(())
    });
    assert_eq!(
        remote.prompts(),
        ["Work on remote studio", "Follow up on studio"]
    );

    // Renaming the Remote from another Client updates the band and selector live with no relaunch.
    tokio.block_on(async {
        local
            .user
            .rename_remote("studio", "desk")
            .await
            .expect("rename studio to desk");
    });
    let desk = Origin::Remote("desk".to_owned());
    served.until("the band reflects the renamed Remote", |rt| {
        (crate::testing::said_by(rt, "band-remote").as_deref() == Some("desk")).then_some(())
    });
    assert_eq!(text_of(&served.rt, "sidebar-scope-label"), "desk");

    // Widening again and opening the local Session names no machine in the header.
    press(&mut served.rt, "sidebar-scope");
    served.until("All workspaces stands in the selector", |rt| {
        find(rt, "scope-all-workspaces")
    });
    press(&mut served.rt, "scope-all-workspaces");
    assert_eq!(text_of(&served.rt, "sidebar-scope-label"), "All workspaces");
    served.until("the local Session returns to the Sidebar", |rt| {
        find(rt, &local_row)
    });
    press(&mut served.rt, &local_row);
    served.until("the local Session opens", |rt| {
        let open = rt.state.model.open().reference()?;
        (open.origin == Origin::Local && open.session_id == local_session).then_some(())
    });
    served.until("the local Session snapshot renders", |rt| {
        row_saying(rt, "Work on local")
    });
    assert!(
        find(&served.rt, "band-remote").is_none(),
        "a Session of this machine's names no machine"
    );

    // Both machines' Sessions stand together, and opening the Remote's leaves the landing here.
    served.until("both local and Remote Sessions stand together", |rt| {
        (find(rt, &local_row).is_some() && find(rt, &remote_row).is_some()).then_some(())
    });
    assert!(
        text_of(&served.rt, &format!("{remote_row}-place-text")).starts_with("desk › "),
        "Remote row names its Remote"
    );
    assert!(
        !text_of(&served.rt, &format!("{local_row}-place-text")).contains('›'),
        "local row names no machine"
    );

    // Open the Remote's Session directly while the landing is on this machine.
    assert_eq!(served.rt.state.model.landing_origin(), &Origin::Local);
    press(&mut served.rt, &remote_row);
    served.until("opening the Remote's Session reads it live", |rt| {
        let open = rt.state.model.open().reference()?;
        if open.origin == desk && open.session_id == remote_session {
            row_saying(rt, "Answered live from studio.")
        } else {
            None
        }
    });
    assert_eq!(served.rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(
        served.rt.state.model.sidebar().scope(),
        &shaman_client_model::listing::ListingScope::AllWorkspaces
    );
    assert_eq!(text_of(&served.rt, "band-remote"), "desk");

    served.close();
    drop(local);
    drop(remote);
}

#[test]
fn a_server_never_onboarded_opens_onboarding_enables_provider_and_marks_onboarded() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start_unonboarded("desktop-not-onboarded"));
    let (mut served, _holder) = on_its_landing(&server);

    // Desktop opens onboarding automatically on Step 1 (Providers) with Claude initially disabled.
    served.until(
        "onboarding opens with the provider inventory loaded",
        |rt| {
            (rt.state.onboarding.is_open()
                && find(
                    rt,
                    &crate::onboarding::provider_card_key(&ProviderId::new("claude")),
                )
                .is_some())
            .then_some(())
        },
    );
    assert!(find(&served.rt, "notice-strip-text").is_none());
    assert!(!served.rt.state.model.settings().provider.claude.enabled);

    // Enable Claude through the real onboarding card and wait for the Server's Settings to confirm it.
    press(
        &mut served.rt,
        &crate::onboarding::provider_card_key(&ProviderId::new("claude")),
    );
    served.until("Claude enablement lands from the Server", |rt| {
        (rt.state.model.settings().provider.claude.enabled
            && rt.state.settings.providers.pending_toggles_empty())
        .then_some(())
    });

    // Step through Derivation -> Workspace roots -> Start using Shaman.
    press(&mut served.rt, crate::onboarding::NEXT_KEY);
    assert_eq!(
        served.rt.state.onboarding.step,
        crate::onboarding::OnboardingStep::Derivation
    );
    press(&mut served.rt, crate::onboarding::NEXT_KEY);
    assert_eq!(
        served.rt.state.onboarding.step,
        crate::onboarding::OnboardingStep::WorkspaceRoots
    );
    press(&mut served.rt, crate::onboarding::NEXT_KEY);

    served.until("onboarding closes and the Server reports onboarded", |rt| {
        (!rt.state.onboarding.is_open() && rt.state.model.local_onboarded() == Some(true))
            .then_some(())
    });

    // Probe Server status directly: health.onboarded is now true.
    let status = tokio
        .block_on(shaman::managed_client::server_status(
            &server.client_config(),
        ))
        .expect("probe Server status");
    assert!(
        matches!(
            &status,
            shaman::managed_client::ServerStatus::Ready(health) if health.onboarded
        ),
        "finishing desktop onboarding must mark the Server onboarded: {status:?}"
    );

    // The reader can immediately start a Session on the newly enabled provider.
    sends_first_prompt(&mut served, "Work after onboarding");
    served.until("the Session opens and delivers the prompt", |rt| {
        rt.state.model.open().snapshot()?;
        (server.prompts() == ["Work after onboarding"]).then_some(())
    });

    served.close();
    drop(server);
}

#[test]
fn reconnecting_after_server_loss_shows_overlay_keeps_open_session_and_draft_and_notices_restart() {
    let tokio = runtime();
    let server1 = tokio.block_on(TestServer::start("desktop-reconnect-served"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let session = tokio.block_on(server1.begin(&workspace(&holder), "Stay open across restart"));
    let mut served = Served::on(&server1);

    // Open the Session and finish Turn 1 so it is persisted to SQLite.
    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    let script = served.until("the Session's Provider starts", |_| server1.script());
    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Still here.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );
    let reply_row = served.until("the Turn completes", |rt| {
        let snapshot = rt.state.model.open().snapshot()?;
        snapshot
            .turns
            .last()
            .filter(|t| t.status == shaman::protocol::TurnStatus::Completed)?;
        row_saying(rt, "Still here.")
    });
    assert_eq!(
        row_text(&served.rt, &reply_row).as_deref(),
        Some("Still here.")
    );

    // Leave an unsent draft in the composer.
    served.rt.state.composer.text = "draft kept in rune window".to_owned();
    served.rt.state.composed();
    served.rt.frame(1.0 / 60.0);

    // Stop Server #1 without a Manual stop so ManagedClient enters recovery.
    let (state, config_root, data_dir, channel) = tokio.block_on(server1.stop_for_replacement());

    // The reconnect overlay appears after the 5ms grace while waiting for Server #2.
    served.until("the reconnect overlay stands after grace", |rt| {
        find(rt, "reconnect-overlay")
    });

    // Start Server #2 on the exact same Channel and SQLite database.
    let server2 = tokio.block_on(TestServer::start_in(state, config_root, data_dir, channel));

    // Reattach clears the overlay, keeps the reader in the open Session with their draft, and shows the restart notice.
    served.until("the overlay clears after reattaching to Server #2", |rt| {
        find(rt, "reconnect-overlay").is_none().then_some(())
    });
    served.until(
        "the open Session stays hydrated and restart notice stands",
        |rt| {
            let snapshot = rt.state.model.open().snapshot()?;
            (snapshot.session.id == session
                && crate::testing::said_by(rt, "notice-strip-text").as_deref()
                    == Some(shaman_client_model::notice::SERVER_RESTARTED))
            .then_some(())
        },
    );
    assert_eq!(served.rt.state.composer.text, "draft kept in rune window");
    let reply_after = row_saying(&served.rt, "Still here.").expect("Transcript kept");
    assert_eq!(
        row_text(&served.rt, &reply_after).as_deref(),
        Some("Still here.")
    );

    served.close();
    drop(server2);
}

#[test]
fn several_queued_prompts_come_back_to_one_composer_when_the_server_stops() {
    let tokio = runtime();
    let server1 = tokio.block_on(TestServer::start("desktop-queued-return-served"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let session = tokio.block_on(server1.begin(&workspace(&holder), "Hold the first turn"));
    let mut served = Served::on(&server1);

    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens with an active Turn", |rt| {
        let snapshot = rt.state.model.open().snapshot()?;
        snapshot
            .turns
            .iter()
            .any(|turn| turn.status == shaman::protocol::TurnStatus::Active)
            .then_some(())
    });

    // Queue three Prompts while Turn 1 is still working.
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    for (index, prompt_text) in ["First queued", "Second queued", "Third queued"]
        .into_iter()
        .enumerate()
    {
        press(&mut served.rt, "composer");
        served.rt.key(KeyEvent {
            key: Key::Text(prompt_text.to_owned()),
            mods: Mods::default(),
        });
        served.rt.key(KeyEvent {
            key: Key::Enter,
            mods: alt,
        });
        served.until("the queued Prompt is admitted as a card", |rt| {
            let queued = rt.state.model.queued_prompts(session);
            (queued.len() == index + 1 && queued.iter().all(|entry| entry.admitted)).then_some(())
        });
    }
    assert!(
        find(&served.rt, crate::composer::queue::QUEUED_PROMPTS_KEY).is_some(),
        "queued cards stand over the composer"
    );
    assert_eq!(served.rt.state.composer.text, "");

    // Stop Server #1 and start Server #2 on the same Channel and SQLite database: Server #2 withdraws
    // every Prompt still waiting, and all three come back to the one composer (first into the empty
    // draft, the others into Prompt history).
    let (state, config_root, data_dir, channel) = tokio.block_on(server1.stop_for_replacement());
    served.until("the reconnect overlay stands after grace", |rt| {
        find(rt, "reconnect-overlay")
    });
    let server2 = tokio.block_on(TestServer::start_in(state, config_root, data_dir, channel));

    served.until(
        "the overlay clears and the earliest Prompt returns to the empty composer",
        |rt| {
            (find(rt, "reconnect-overlay").is_none()
                && rt.state.model.queued_prompts(session).is_empty()
                && rt.state.composer.text == "First queued")
                .then_some(())
        },
    );
    assert!(
        server2.prompts().is_empty(),
        "none of the returned Prompts is sent again by itself"
    );

    // The remaining two Prompts wait in Prompt history (latest nearest when pressing ↑).
    served.rt.update(|window, _| {
        window.composer.focused = true;
        window.composer.set_caret(0);
    });
    served.rt.frame(1.0 / 60.0);
    served.rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(served.rt.state.composer.text, "Third queued");
    served.rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(served.rt.state.composer.text, "Second queued");

    served.close();
    drop(server2);
}

#[test]
fn refused_steers_stand_first_in_queue_and_several_return_to_one_composer_when_turn_fails() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-refused-steers-served"));
    server.set_refuse_steers(true);
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let session = tokio.block_on(server.begin(&workspace(&holder), "Hold turn for refused steers"));
    let mut served = Served::on(&server);

    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens with an active Turn", |rt| {
        let snapshot = rt.state.model.open().snapshot()?;
        snapshot
            .turns
            .iter()
            .any(|turn| turn.status == shaman::protocol::TurnStatus::Active)
            .then_some(())
    });
    let script = served.until("the Session's Provider starts", |_| server.script());

    // Queue one Prompt first, then send two steers that the Provider refuses.
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    press(&mut served.rt, "composer");
    served.rt.key(KeyEvent {
        key: Key::Text("Queued after".to_owned()),
        mods: Mods::default(),
    });
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: alt,
    });
    served.until("the queued Prompt is admitted", |rt| {
        let queued = rt.state.model.queued_prompts(session);
        (queued.len() == 1 && queued[0].admitted).then_some(())
    });

    for (expected_refused, text) in [(1, "First refused steer"), (2, "Second refused steer")] {
        press(&mut served.rt, "composer");
        served.rt.key(KeyEvent {
            key: Key::Text(text.to_owned()),
            mods: Mods::default(),
        });
        served.rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        served.until(
            "the refused steer moves into the queue ahead of queued Prompts",
            |rt| {
                let queued = rt.state.model.queued_prompts(session);
                let refused_count = queued.iter().filter(|entry| entry.refused).count();
                (refused_count == expected_refused).then_some(())
            },
        );
    }

    let queued = served.rt.state.model.queued_prompts(session);
    assert_eq!(queued.len(), 3);
    assert!(queued[0].refused && queued[0].text == "First refused steer");
    assert!(queued[1].refused && queued[1].text == "Second refused steer");
    assert!(!queued[2].refused && queued[2].text == "Queued after");
    assert_eq!(
        text_of(
            &served.rt,
            &crate::composer::queue::card_status_key(queued[0].id)
        ),
        crate::composer::queue::WAITING_FOR_TURN
    );

    // Fail the active Turn: both refused steers come back to the composer (first in the draft, second
    // in Prompt history) and the composer line says once why they were not sent.
    say(
        &script,
        [ProviderEvent::TurnFailed {
            message: "provider error".to_owned(),
        }],
    );
    served.until(
        "both steers return to the composer and the composer line explains once",
        |rt| {
            (rt.state.composer.text == "First refused steer" && find(rt, "composer-line").is_some())
                .then_some(())
        },
    );
    let line = text_of(&served.rt, "composer-line");
    assert!(
        line.contains("were not sent")
            && line.contains("the turn failed first")
            && line.contains("prompt history"),
        "composer line explains returned steers: {line}"
    );
    served.rt.update(|window, _| {
        window.composer.focused = true;
        window.composer.set_caret(0);
    });
    served.rt.frame(1.0 / 60.0);
    served.rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(served.rt.state.composer.text, "Second refused steer");

    served.close();
    drop(server);
}

#[test]
fn two_models_over_one_server_in_process_call_for_the_same_session_and_stand_in_holds_one() {
    use crate::notifications::{NotificationPoster, notification_id};
    use crate::os::{OsNotification, RecordingNotifications};
    use shaman::protocol::Origin;

    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-notifications-two-models"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let session = tokio.block_on(server.begin(&workspace(&holder), "Shared turn finished"));
    let session_ref = SessionReference::new(Origin::Local, session);

    let (backend, recorded) = RecordingNotifications::new();
    let poster = NotificationPoster::new(Box::new(backend), false);

    let mut first = Served::on_with_poster(&server, poster.clone(), recorded.clone());
    let mut second = Served::on_with_poster(&server, poster.clone(), recorded.clone());
    for served in [&mut first, &mut second] {
        served.rt.update(|window, _| {
            window
                .model
                .set_notification_hold_delay(Duration::from_millis(5));
        });
    }

    fn until_both(
        first: &mut Served,
        second: &mut Served,
        what: &str,
        mut ready: impl FnMut(&Served, &Served) -> bool,
    ) {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        loop {
            first.pump();
            second.pump();
            if ready(first, second) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // Wait until both models hold the initial baseline listing (raising nothing at start).
    until_both(
        &mut first,
        &mut second,
        "both models to establish initial notification baseline",
        |first, second| {
            let loaded = |served: &Served| {
                served
                    .rt
                    .state
                    .model
                    .notifications()
                    .sessions_for(&Origin::Local)
                    .iter()
                    .any(|item| item.id() == session)
            };
            loaded(first) && loaded(second) && server.script().is_some()
        },
    );
    assert!(
        recorded.standing().is_empty(),
        "initial baseline raises nothing"
    );

    // Complete the Turn on the Server: both models receive the update, run their hold timer through
    // `shaman-client-runtime`, and call into the ONE shared poster for the same Session.
    let script = server.script().expect("scripted Provider started");
    say(&script, [ProviderEvent::TurnCompleted]);

    until_both(
        &mut first,
        &mut second,
        "both models to raise Notification for the finished Turn",
        |first, second| {
            first
                .rt
                .state
                .model
                .notifications()
                .standing_for(&session_ref)
                .is_some()
                && second
                    .rt
                    .state
                    .model
                    .notifications()
                    .standing_for(&session_ref)
                    .is_some()
        },
    );

    // The recording stand-in holds exactly ONE Notification for the Session.
    assert_eq!(
        recorded.standing(),
        [OsNotification {
            id: notification_id(&session_ref),
            title: "Shared turn finished".to_owned(),
            body: "Finished\nscripted".to_owned(),
        }]
    );

    // Opening the Session in the first window reports it Viewed and withdraws the standing Notification.
    let row = crate::sessions::key_of(&session_ref);
    first.until("the Session row is drawn", |rt| find(rt, &row));
    press(&mut first.rt, &row);
    until_both(
        &mut first,
        &mut second,
        "Notification withdrawal after Viewing",
        |_, _| recorded.standing().is_empty(),
    );

    first.close();
    second.close();
    drop(server);
}

#[test]
fn a_paired_remotes_notification_opens_its_session_and_leaves_the_landing_here() {
    use crate::notifications::notification_id;
    use crate::os::{NotificationPress, OsNotification};
    use shaman::protocol::Origin;

    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-notif-remote-local"));
    let remote = tokio.block_on(TestServer::start("desktop-notif-remote-peer"));
    let remote_addr = tokio.block_on(remote.enable_serving());
    tokio.block_on(local.pair_with("studio", &remote, remote_addr));

    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let remote_session = tokio.block_on(remote.begin(&workspace(&holder), "Remote build"));
    let studio = Origin::Remote("studio".to_owned());
    let remote_ref = SessionReference::new(studio.clone(), remote_session);

    let mut served = Served::on(&local);
    served.rt.update(|window, _| {
        window
            .model
            .set_notification_hold_delay(Duration::from_millis(5));
    });

    // Landing stays Local; the paired Remote's catalog is held automatically for Notifications.
    served.until("paired Remote notification baseline is loaded", |rt| {
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        rt.state
            .model
            .notifications()
            .sessions_for(&studio)
            .iter()
            .any(|item| item.id() == remote_session)
            .then_some(())
    });
    let script = served.until("Remote Provider started", |_| remote.script());
    assert!(served.recorded.notifications.standing().is_empty());

    // Complete the Turn on the Remote Server.
    say(&script, [ProviderEvent::TurnCompleted]);
    let expected = OsNotification {
        id: notification_id(&remote_ref),
        title: "Remote build".to_owned(),
        body: "Finished\nstudio › scripted".to_owned(),
    };
    let recorded_notifs = served.recorded.notifications.clone();
    served.until("Remote Notification is raised", |_| {
        (recorded_notifs.standing() == [expected.clone()]).then_some(())
    });

    // Pressing the Notification brings the window forward and opens the Session, the landing staying here.
    let press_id = expected.id.clone();
    served.rt.update(move |window, _| {
        window.notification_pressed(NotificationPress {
            id: press_id,
            activation_token: None,
        });
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(*served.recorded.brought_forward.borrow(), 1);
    assert_eq!(served.rt.state.model.landing_origin(), &Origin::Local);
    served.until("Remote Session opens", |rt| {
        (rt.state.model.open().reference() == Some(&remote_ref)).then_some(())
    });
    assert!(
        served.recorded.notifications.standing().is_empty(),
        "opening the Session withdraws its standing Notification"
    );

    served.close();
    drop(local);
    drop(remote);
}

/// A loopback TCP proxy between two in-process Servers that can pause forwarding or cut all connections on command.
struct ToggleProxy {
    address: std::net::SocketAddr,
    online: tokio::sync::watch::Sender<bool>,
    paused: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl ToggleProxy {
    async fn start(target: std::net::SocketAddr) -> ToggleProxy {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind loopback ToggleProxy");
        let address = listener.local_addr().expect("ToggleProxy address");
        let (online, online_rx) = tokio::sync::watch::channel(true);
        let (paused, paused_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            loop {
                let Ok((inbound, _)) = listener.accept().await else {
                    break;
                };
                if !*online_rx.borrow() {
                    drop(inbound);
                    continue;
                }
                let mut online_conn = online_rx.clone();
                let paused_conn = paused_rx.clone();
                tokio::spawn(async move {
                    let Ok(outbound) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    let (mut in_r, mut in_w) = inbound.into_split();
                    let (mut out_r, mut out_w) = outbound.into_split();
                    let mut paused_a = paused_conn.clone();
                    let mut paused_b = paused_conn;
                    let c2s = async move {
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut buf = [0u8; 8192];
                        while let Ok(n) = in_r.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if paused_a.wait_for(|p| !*p).await.is_err() {
                                break;
                            }
                            if out_w.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    };
                    let s2c = async move {
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut buf = [0u8; 8192];
                        while let Ok(n) = out_r.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if paused_b.wait_for(|p| !*p).await.is_err() {
                                break;
                            }
                            if in_w.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::select! {
                        _ = c2s => {}
                        _ = s2c => {}
                        _ = online_conn.wait_for(|v| !*v) => {}
                    }
                });
            }
        });
        ToggleProxy {
            address,
            online,
            paused,
            task,
        }
    }

    fn set_online(&self, online: bool) {
        let _ = self.online.send(online);
    }

    fn set_paused(&self, paused: bool) {
        let _ = self.paused.send(paused);
    }
}

impl Drop for ToggleProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn is_disabled_a11y(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .is_some_and(|(_, node)| node.is_disabled())
}

#[test]
fn unreachable_remote_open_session_states_words_intervention_and_transcript_catching_up_on_two_servers()
 {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-unreach-local-1"));
    let studio = tokio.block_on(TestServer::start("desktop-unreach-studio-1"));
    let serving_addr = tokio.block_on(studio.enable_serving());
    let proxy = tokio.block_on(ToggleProxy::start(serving_addr));
    tokio.block_on(local.pair_with("studio", &studio, proxy.address));

    let holder = tempfile::tempdir().expect("workspace holder");
    let studio_ws = workspace(&holder);
    let session_id = tokio.block_on(studio.begin(&studio_ws, "Run remote diagnostics"));

    let mut served = Served::on(&local);
    let remote = shaman::protocol::Origin::Remote("studio".to_owned());
    let reference = SessionReference::new(remote.clone(), session_id);

    served.until("paired Remote studio appears", |rt| {
        rt.state
            .model
            .remotes()
            .listed()
            .iter()
            .any(|r| r.name == "studio")
            .then_some(())
    });
    served.rt.update({
        let remote = remote.clone();
        move |w, _| w.move_landing(remote)
    });
    let row = crate::sessions::key_of(&reference);
    served.until("Remote Session row appears in Sidebar", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("Remote Session opens with active Turn", |rt| {
        let snapshot = rt.state.model.open().snapshot()?;
        snapshot
            .turns
            .iter()
            .any(|turn| turn.status == shaman::protocol::TurnStatus::Active)
            .then_some(())
    });

    // Raise a pending Approval on studio's active Turn so it takes the composer's place.
    let script = served.until("studio Provider started", |_| studio.script());
    let approval_id = ApprovalId::new();
    say(
        &script,
        [ProviderEvent::ApprovalRequested {
            approval: shaman::protocol::Approval {
                id: approval_id,
                subject: shaman::protocol::ApprovalSubject::Network {
                    host_or_url: "https://registry.example.test".to_owned(),
                },
                reason: Some("Fetch package metadata".to_owned()),
            },
            tool_activity_id: None,
        }],
    );
    served.until("pending Approval stands in composer's place", |rt| {
        find(rt, crate::approval::APPROVAL_PANEL_KEY)
    });

    // Cut the wire to studio: band reads `unreachable`, composer line reads `studio is unreachable` + `Try again`,
    // Turn stills to "Working when studio last answered" with no Stop & Esc inert, and the Approval leaves the
    // composer's place so the reader can type a draft.
    proxy.set_online(false);
    served.until("unreachable line and stilled Turn appear", |rt| {
        (find(rt, "band-unreachable").is_some()
            && find(rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_some()
            && find(rt, crate::approval::APPROVAL_PANEL_KEY).is_none())
        .then_some(())
    });

    assert_eq!(
        text_of(&served.rt, "band-unreachable"),
        crate::unreachable::UNREACHABLE
    );
    assert_eq!(
        text_of(&served.rt, crate::unreachable::UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );
    assert_eq!(
        text_of(&served.rt, crate::unreachable::UNREACHABLE_ACTION_KEY),
        crate::unreachable::TRY_AGAIN
    );
    assert_eq!(
        text_of(&served.rt, "working-indicator-label"),
        "Working when studio last answered"
    );
    assert!(find(&served.rt, "working-indicator-stilled-mark").is_some());
    assert!(is_disabled_a11y(&served.rt, "composer-button"));
    assert_eq!(text_of(&served.rt, "composer-button"), "Send");

    // Esc arms nothing while unreachable.
    served.rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    served.pump();
    assert!(!served.rt.state.model.interrupt_armed());

    // Type a draft while the Approval is held out of sight.
    served.rt.update(|w, _| {
        w.composer.text = "Draft kept across outage".to_owned();
        w.composed();
    });
    served.pump();

    // Pressing "Try again" flips to disabled "Trying…" until the attempt answers or fails.
    press(&mut served.rt, crate::unreachable::UNREACHABLE_ACTION_KEY);
    assert_eq!(
        text_of(&served.rt, crate::unreachable::UNREACHABLE_ACTION_KEY),
        crate::unreachable::TRYING
    );
    assert!(is_disabled_a11y(
        &served.rt,
        crate::unreachable::UNREACHABLE_ACTION_KEY
    ));
    served.until("failed retry attempt returns button to Try again", |rt| {
        (text_of(rt, crate::unreachable::UNREACHABLE_ACTION_KEY) == crate::unreachable::TRY_AGAIN)
            .then_some(())
    });

    // ⌘R / Ctrl+R retries the Unreachable Remote as well.
    let retry_mods = match served.rt.state.platform {
        crate::platform::Platform::Mac => Mods {
            cmd: true,
            ..Mods::default()
        },
        crate::platform::Platform::Windows | crate::platform::Platform::Linux => Mods {
            ctrl: true,
            ..Mods::default()
        },
    };
    served.rt.key(KeyEvent {
        key: Key::Command('r'),
        mods: retry_mods,
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(
        text_of(&served.rt, crate::unreachable::UNREACHABLE_ACTION_KEY),
        crate::unreachable::TRYING
    );

    // Reconnect while the Approval is still pending: Approval retakes the composer's place with the draft kept,
    // and what was shown of the loss leaves with nothing said.
    proxy.set_online(true);
    served.until(
        "Approval retakes composer's place when studio answers",
        |rt| {
            (find(rt, crate::approval::APPROVAL_PANEL_KEY).is_some()
                && find(rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_none()
                && find(rt, "band-unreachable").is_none())
            .then_some(())
        },
    );
    assert!(
        served.rt.state.model.composer_line().is_none(),
        "nothing is said when studio answers"
    );
    let draft_key = served.rt.state.model.draft_in_view();
    assert_eq!(
        served.rt.state.model.drafts().text(&draft_key),
        "Draft kept across outage"
    );

    // Cut the wire a second time; while studio is unreachable, complete the Turn on studio directly so the
    // composer line and Transcript ride separate streams and the Transcript is not yet fresh when the catalog returns.
    proxy.set_online(false);
    served.until("second outage shows unreachable line", |rt| {
        (find(rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_some()
            && find(rt, crate::approval::APPROVAL_PANEL_KEY).is_none())
        .then_some(())
    });
    // The locally cached Transcript still holds the stale pending Approval before studio's fresh snapshot arrives.
    assert!(
        served
            .rt
            .state
            .model
            .open()
            .snapshot()
            .is_some_and(|snap| snap.pending_approvals.contains(&approval_id)),
        "cached Transcript is not yet fresh while studio is unreachable"
    );
    tokio
        .block_on(
            studio
                .user
                .submit_decision(session_id, approval_id, Decision::Accept),
        )
        .expect("accept approval on studio while unreachable");
    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: "Finished while studio was unreachable.".to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );

    // Reconnect: the unreachable line leaves, the resubscribed fresh Transcript clears the stale pending Approval
    // and lands the completed Message, no spurious Finished/Failed OS Notification is raised by recovery, and the
    // reader's draft stays kept in the composer.
    proxy.set_online(true);
    let finished_row = served.until("fresh Transcript arrives with completed Message", |rt| {
        if find(rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_some() {
            return None;
        }
        row_saying(rt, "Finished while studio was unreachable.")
    });
    served.until("completed Message row is drawn", |rt| {
        row_text(rt, &finished_row)
    });
    assert_eq!(
        row_text(&served.rt, &finished_row).as_deref(),
        Some("Finished while studio was unreachable.")
    );
    assert_eq!(
        served.rt.state.model.pending_approval_count(),
        0,
        "stale pending Approval clears once the fresh resubscribed Transcript lands"
    );
    assert!(
        find(&served.rt, crate::approval::APPROVAL_PANEL_KEY).is_none(),
        "resolved Approval does not retake the composer's place"
    );
    assert!(served.rt.state.model.composer_line().is_none());
    assert_eq!(served.rt.state.composer.text, "Draft kept across outage");
    assert!(
        served.recorded.notifications.standing().is_empty(),
        "Remote recovery and resubscribe raise no spurious Finished or Failed Notification"
    );

    served.close();
    drop(proxy);
    drop(studio);
    drop(local);
}

#[test]
fn unreachable_remote_refused_act_inside_grace_and_landing_on_two_servers() {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-unreach-local-2"));
    let studio = tokio.block_on(TestServer::start("desktop-unreach-studio-2"));
    let serving_addr = tokio.block_on(studio.enable_serving());
    let proxy = tokio.block_on(ToggleProxy::start(serving_addr));
    tokio.block_on(local.pair_with("studio", &studio, proxy.address));

    // Inject a long grace so it never expires on its own: refusal inside grace must reveal the line immediately.
    let mut served = Served::on_with_grace(&local, Duration::from_secs(60));
    let holder = tempfile::tempdir().expect("workspace holder");
    let studio_ws =
        shaman::paths::canonical(workspace(&holder)).expect("read the workspace canonically");
    let remote = shaman::protocol::Origin::Remote("studio".to_owned());

    served.until("paired Remote studio appears", |rt| {
        rt.state
            .model
            .remotes()
            .listed()
            .iter()
            .any(|r| r.name == "studio")
            .then_some(())
    });
    served.rt.update({
        let (remote, there) = (remote.clone(), studio_ws.clone());
        move |w, _| {
            crate::testing::chose_on(w, remote.clone(), &there);
            w.move_landing(remote);
        }
    });
    served.until("Landing reading for studio resolves", |rt| {
        rt.state
            .model
            .landing()
            .execution_directory()
            .is_some_and(|p| p.is_absolute())
            .then_some(())
    });

    // Cut the wire: inside the grace period nothing unreachable is drawn yet.
    proxy.set_online(false);
    served.until("model marks studio unreachable inside grace", |rt| {
        rt.state
            .model
            .connection()
            .is_unreachable(&remote)
            .then_some(())
    });
    assert!(find(&served.rt, "band-unreachable").is_none());
    assert!(find(&served.rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_none());

    // Pressing the Workspace reading inside grace opens no picker, says why, and shows the unreachable line at once.
    press(&mut served.rt, "reading-workspace");
    served.pump();
    assert!(find(&served.rt, "workspace-picker-dialog").is_none());
    assert_eq!(
        text_of(&served.rt, "band-unreachable"),
        crate::unreachable::UNREACHABLE
    );
    assert_eq!(
        text_of(&served.rt, crate::unreachable::UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );
    assert!(
        served
            .rt
            .state
            .model
            .composer_line()
            .is_some_and(|line| line.contains("studio"))
    );

    // Sending a Prompt toward the Unreachable Remote on Landing is refused and kept.
    served.rt.update(|w, _| {
        w.composer.text = "Do not send while unreachable".to_owned();
        w.composed();
        w.submit(shaman::protocol::PromptDelivery::Queue);
    });
    served.pump();
    assert_eq!(
        served.rt.state.composer.text,
        "Do not send while unreachable"
    );
    assert!(served.rt.state.model.provisional().is_none());
    assert!(studio.prompts().is_empty());

    // Reconnect: unreachable indicators and refusal clear silently.
    proxy.set_online(true);
    served.until("studio answers again on Landing", |rt| {
        (!rt.state.model.connection().is_unreachable(&remote)
            && find(rt, "band-unreachable").is_none()
            && find(rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_none())
        .then_some(())
    });
    assert!(served.rt.state.model.composer_line().is_none());

    served.close();
    drop(proxy);
    drop(studio);
    drop(local);
}

#[test]
fn unreachable_remote_unheld_session_waits_and_opens_automatically_on_two_servers() {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-unreach-local-3"));
    let studio = tokio.block_on(TestServer::start("desktop-unreach-studio-3"));
    let serving_addr = tokio.block_on(studio.enable_serving());
    let proxy = tokio.block_on(ToggleProxy::start(serving_addr));
    tokio.block_on(local.pair_with("studio", &studio, proxy.address));

    let holder = tempfile::tempdir().expect("workspace holder");
    let studio_ws = workspace(&holder);
    let session_id = tokio.block_on(studio.begin(&studio_ws, "Waiting to open on studio"));

    let mut served = Served::on(&local);
    let remote = shaman::protocol::Origin::Remote("studio".to_owned());
    let reference = SessionReference::new(remote.clone(), session_id);

    served.until("paired Remote studio appears", |rt| {
        rt.state
            .model
            .remotes()
            .listed()
            .iter()
            .any(|r| r.name == "studio")
            .then_some(())
    });
    served.rt.update({
        let remote = remote.clone();
        move |w, _| w.move_landing(remote)
    });
    let row = crate::sessions::key_of(&reference);
    served.until("unheld Remote Session row appears in Sidebar", |rt| {
        find(rt, &row)
    });

    // Cut the wire before the reader has ever opened the Session.
    proxy.set_online(false);
    served.until("studio becomes unreachable", |rt| {
        find(rt, crate::unreachable::UNREACHABLE_LINE_KEY)
    });

    // Click the unheld Session row: band shows its last known Title + `unreachable`, main view waits to open.
    press(&mut served.rt, &row);
    served.until("unheld Session shows waiting-for-remote text", |rt| {
        find(rt, "opening-waiting-remote")
    });
    assert_eq!(
        text_of(&served.rt, "band-title"),
        "Waiting to open on studio"
    );
    assert_eq!(
        text_of(&served.rt, "band-unreachable"),
        crate::unreachable::UNREACHABLE
    );
    assert_eq!(
        text_of(&served.rt, "opening-waiting-remote"),
        "studio is unreachable. This session opens when it answers."
    );

    // Restore the wire: the Session opens by itself with no second press.
    proxy.set_online(true);
    let opened_row = served.until("waiting Session opens automatically on recovery", |rt| {
        rt.state.model.open().snapshot()?;
        row_saying(rt, "Waiting to open on studio")
    });
    assert_eq!(
        row_text(&served.rt, &opened_row).as_deref(),
        Some("Waiting to open on studio")
    );
    assert!(find(&served.rt, "band-unreachable").is_none());
    assert!(find(&served.rt, "opening-waiting-remote").is_none());

    served.close();
    drop(proxy);
    drop(studio);
    drop(local);
}

#[test]
fn unreachable_remote_provisional_beginning_caught_on_its_way_asks_again_once_on_two_servers() {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-unreach-local-4"));
    let studio = tokio.block_on(TestServer::start("desktop-unreach-studio-4"));
    let serving_addr = tokio.block_on(studio.enable_serving());
    let proxy = tokio.block_on(ToggleProxy::start(serving_addr));
    tokio.block_on(local.pair_with("studio", &studio, proxy.address));

    let holder = tempfile::tempdir().expect("workspace holder");
    let studio_ws =
        shaman::paths::canonical(workspace(&holder)).expect("read the workspace canonically");
    let mut served = Served::on(&local);
    let remote = shaman::protocol::Origin::Remote("studio".to_owned());

    served.until("paired Remote studio appears", |rt| {
        rt.state
            .model
            .remotes()
            .listed()
            .iter()
            .any(|r| r.name == "studio")
            .then_some(())
    });
    served.rt.update({
        let (remote, there) = (remote.clone(), studio_ws.clone());
        move |w, _| {
            crate::testing::chose_on(w, remote.clone(), &there);
            w.move_landing(remote);
        }
    });
    served.until("Landing reading for studio resolves", |rt| {
        rt.state
            .model
            .landing()
            .execution_directory()
            .is_some_and(|p| p.is_absolute())
            .then_some(())
    });
    // Pause forwarding so the CreateSession request is caught in flight before reaching studio.
    proxy.set_paused(true);
    served.rt.update(|w, _| {
        w.composer.text = "Begin on studio across outage".to_owned();
        w.composed();
        w.submit(shaman::protocol::PromptDelivery::Queue);
    });
    served.until("Provisional Session takes the view", |rt| {
        rt.state.model.provisional().map(|_| ())
    });

    // Cut the wire while the beginning is on its way.
    proxy.set_online(false);
    served.until("Provisional row reads stopped answering", |rt| {
        find(rt, "provisional-error")
    });
    assert_eq!(
        text_of(&served.rt, "provisional-error"),
        "studio stopped answering before this session began."
    );
    assert!(is_disabled_a11y(&served.rt, "provisional-retry"));

    // Restore the wire: the Client asks again by itself, once, and the real Session opens in place.
    proxy.set_paused(false);
    proxy.set_online(true);
    let prompt_row = served.until(
        "Provisional Session is asked again and opens in place",
        |rt| {
            if rt.state.model.provisional().is_some() {
                return None;
            }
            rt.state.model.open().snapshot()?;
            row_saying(rt, "Begin on studio across outage")
        },
    );
    assert_eq!(
        row_text(&served.rt, &prompt_row).as_deref(),
        Some("Begin on studio across outage")
    );
    assert_eq!(
        served.rt.state.model.open().reference().map(|r| &r.origin),
        Some(&remote),
        "opened Session lives on studio"
    );
    served.until("studio Provider began the single Turn", |_| {
        (!studio.prompts().is_empty()).then_some(())
    });
    assert_eq!(
        studio.prompts(),
        vec!["Begin on studio across outage".to_owned()],
        "beginning is asked again once, creating a single Session on studio"
    );
    let listed = tokio
        .block_on(studio.user.list_sessions(Default::default()))
        .expect("list Sessions on studio");
    assert_eq!(listed.len(), 1, "only one Session was created on studio");

    served.close();
    drop(proxy);
    drop(studio);
    drop(local);
}

#[test]
fn pairing_revoked_under_open_session_from_each_end_leaves_for_landing_on_two_servers() {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-revoke-local-1"));
    tokio
        .block_on(local.user.mark_onboarded())
        .expect("mark local Server onboarded");
    let studio = tokio.block_on(TestServer::start("desktop-revoke-studio-1"));
    let serving_addr = tokio.block_on(studio.enable_serving());
    tokio.block_on(local.pair_with("studio", &studio, serving_addr));

    let holder = tempfile::tempdir().expect("workspace holder");
    let studio_ws = workspace(&holder);
    let session_id = tokio.block_on(studio.begin(&studio_ws, "Open on studio before revocation"));

    let (mut served, _local_holder) = on_its_landing(&local);
    let remote = shaman::protocol::Origin::Remote("studio".to_owned());
    let reference = SessionReference::new(remote.clone(), session_id);

    served.until("paired Remote studio appears", |rt| {
        rt.state
            .model
            .remotes()
            .listed()
            .iter()
            .any(|r| r.name == "studio")
            .then_some(())
    });

    // --- End 1: revoked from THIS machine's Server (`local.user.remove_remote`) ---
    served.rt.update(|w, _| {
        w.composer.text = "Landing draft before local removal".to_owned();
        w.composed();
    });
    served.pump();

    served.rt.update({
        let remote = remote.clone();
        move |w, _| w.move_landing(remote)
    });
    let row = crate::sessions::key_of(&reference);
    served.until("Remote Session row appears in Sidebar", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("Remote Session opens on studio", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    served.rt.update(|w, _| {
        w.composer.text = "Session draft before local removal".to_owned();
        w.composed();
    });
    served.pump();

    tokio
        .block_on(local.user.remove_remote("studio"))
        .expect("remove studio from local Server");

    served.until(
        "local removal leaves for Local Landing with notice strip",
        |rt| {
            (*rt.state.model.landing_origin() == shaman::protocol::Origin::Local
                && rt.state.model.open().route().is_none()
                && find(rt, "notice-strip-text").is_some())
            .then_some(())
        },
    );
    assert_eq!(
        text_of(&served.rt, "notice-strip-text"),
        "studio was removed from this machine."
    );
    assert_eq!(
        served.rt.state.model.composer_line(),
        None,
        "composer line stays clean on Landing"
    );
    assert_eq!(
        served.rt.state.composer.text,
        "Session draft before local removal"
    );
    // Up at the start of the Landing composer recalls what the Landing held before.
    served.rt.update(|w, _| {
        w.composer.anchor = 0;
        w.composer.focus = 0;
        w.composer.focused = true;
    });
    served.rt.frame(1.0 / 60.0);
    served.rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(
        served.rt.state.composer.text,
        "Landing draft before local removal"
    );
    assert!(served.rt.state.model.remotes().named("studio").is_none());

    // Dismiss the first notice before testing revocation from the Remote end.
    press(&mut served.rt, "notice-strip-close");
    served.pump();
    assert!(find(&served.rt, "notice-strip-text").is_none());

    // --- End 2: re-pair and revoke from the REMOTE Server (`studio.user.remove_peer`) ---
    tokio.block_on(local.pair_with("studio", &studio, serving_addr));
    served.until("re-paired studio appears", |rt| {
        rt.state
            .model
            .remotes()
            .named("studio")
            .is_some_and(|r| r.status == shaman::protocol::RemoteStatus::Available)
            .then_some(())
    });

    served.rt.update(|w, _| {
        w.composer.text = "Landing draft before remote revoke".to_owned();
        w.composed();
    });
    served.pump();

    served.rt.update({
        let remote = remote.clone();
        move |w, _| w.move_landing(remote)
    });
    served.until("Remote Session row appears again in Sidebar", |rt| {
        find(rt, &row)
    });
    press(&mut served.rt, &row);
    served.until("Remote Session opens again on studio", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    served.rt.update(|w, _| {
        w.composer.text = "Session draft before studio revoked".to_owned();
        w.composed();
    });
    served.pump();

    let peers = tokio
        .block_on(studio.user.list_peers())
        .expect("list Peers on studio");
    assert_eq!(
        peers.len(),
        1,
        "local Server is paired as one Peer on studio"
    );
    tokio
        .block_on(studio.user.remove_peer(&peers[0].id))
        .expect("revoke local Server on studio");

    served.until(
        "remote revocation leaves for Local Landing with notice strip",
        |rt| {
            (*rt.state.model.landing_origin() == shaman::protocol::Origin::Local
                && rt.state.model.open().route().is_none()
                && find(rt, "notice-strip-text").is_some())
            .then_some(())
        },
    );
    assert_eq!(
        served.rt.state.notices.current().map(|n| n.text.as_str()),
        Some("studio removed this machine. Pair again with a fresh invite using `/pair`.")
    );
    assert_eq!(
        text_of(&served.rt, "notice-strip-text"),
        "studio removed this machine. Pair again with a fresh invite using /pair."
    );
    assert_eq!(
        served.rt.state.model.composer_line(),
        None,
        "composer line stays clean on Landing"
    );
    assert_eq!(
        served.rt.state.composer.text,
        "Session draft before studio revoked"
    );
    served.rt.update(|w, _| {
        w.composer.anchor = 0;
        w.composer.focus = 0;
        w.composer.focused = true;
    });
    served.rt.frame(1.0 / 60.0);
    served.rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    assert_eq!(
        served.rt.state.composer.text,
        "Landing draft before remote revoke"
    );

    served.close();
    drop(studio);
    drop(local);
}

#[test]
fn pairing_revoked_while_landing_is_elsewhere_removes_rows_silently_on_two_servers() {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-revoke-local-2"));
    tokio
        .block_on(local.user.mark_onboarded())
        .expect("mark local Server onboarded");
    let studio = tokio.block_on(TestServer::start("desktop-revoke-studio-2"));
    let serving_addr = tokio.block_on(studio.enable_serving());
    tokio.block_on(local.pair_with("studio", &studio, serving_addr));

    let holder = tempfile::tempdir().expect("workspace holder");
    let local_ws = workspace(&holder);
    let studio_ws = workspace(&holder);
    let local_session_id = tokio.block_on(local.begin(&local_ws, "Local session stays open"));
    let studio_session_id = tokio.block_on(studio.begin(&studio_ws, "Studio row"));

    let (mut served, _local_holder) = on_its_landing(&local);
    let remote = shaman::protocol::Origin::Remote("studio".to_owned());
    let local_ref = SessionReference::new(shaman::protocol::Origin::Local, local_session_id);
    let studio_ref = SessionReference::new(remote.clone(), studio_session_id);

    served.until("paired Remote studio appears", |rt| {
        rt.state.model.remotes().named("studio").map(|_| ())
    });

    // Open the Local Session, studio's row standing beside it.
    let local_row = crate::sessions::key_of(&local_ref);
    let studio_row = crate::sessions::key_of(&studio_ref);
    served.until("both Local and studio rows appear", |rt| {
        (find(rt, &local_row).is_some() && find(rt, &studio_row).is_some()).then_some(())
    });
    press(&mut served.rt, &local_row);
    served.until("Local Session opens", |rt| {
        (rt.state.model.open().reference() == Some(&local_ref)).then_some(())
    });

    // Revoke from studio while the Landing is Local: studio's row leaves and nothing is said.
    let peers = tokio
        .block_on(studio.user.list_peers())
        .expect("list Peers on studio");
    tokio
        .block_on(studio.user.remove_peer(&peers[0].id))
        .expect("revoke local Server on studio");
    served.until("revoked studio row leaves the Sidebar", |rt| {
        find(rt, &studio_row).is_none().then_some(())
    });
    assert!(
        find(&served.rt, "notice-strip-text").is_none(),
        "nothing is said when the Landing stood elsewhere"
    );
    assert_eq!(
        served.rt.state.model.landing_origin(),
        &shaman::protocol::Origin::Local
    );
    assert_eq!(served.rt.state.model.open().reference(), Some(&local_ref));

    // Re-pair under `desk`, wait for its row, then remove from local Server:
    // desk's row leaves and nothing is said.
    tokio.block_on(local.pair_with("desk", &studio, serving_addr));
    let desk_ref = SessionReference::new(
        shaman::protocol::Origin::Remote("desk".to_owned()),
        studio_session_id,
    );
    let desk_row = crate::sessions::key_of(&desk_ref);
    served.until("re-paired desk row appears", |rt| find(rt, &desk_row));
    tokio
        .block_on(local.user.remove_remote("desk"))
        .expect("remove desk from local Server");
    served.until("removed desk row leaves the Sidebar", |rt| {
        find(rt, &desk_row).is_none().then_some(())
    });
    assert!(
        find(&served.rt, "notice-strip-text").is_none(),
        "nothing is said on local removal when the Landing stood elsewhere"
    );
    assert_eq!(served.rt.state.model.open().reference(), Some(&local_ref));

    served.close();
    drop(studio);
    drop(local);
}

#[test]
fn a_message_picture_is_kept_by_the_server_fetched_over_http_drawn_and_opened_in_the_viewer() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-pictures"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let ws = workspace(&holder);
    let docs = ws.join("docs");
    std::fs::create_dir_all(&docs).expect("make docs directory");

    let inline_bytes = crate::pictures::assets::solid_png(200, 120, [52, 148, 212]);
    let tile_bytes = crate::pictures::assets::solid_png(160, 160, [68, 172, 118]);
    let inline_path = docs.join("inline.png");
    let tile_path = docs.join("tile.png");
    std::fs::write(&inline_path, &inline_bytes).expect("write inline.png");
    std::fs::write(&tile_path, &tile_bytes).expect("write tile.png");

    let session = tokio.block_on(server.begin(&ws, "Show the charts"));
    let mut served = Served::on(&server);

    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot()?;
        row_saying(rt, "Show the charts")
    });

    let script = served.until("the Session's Provider starts", |_| server.script());
    let content = "Here is the chart:\n\n![Inline chart](docs/inline.png)\n\nAlso see `docs/tile.png` and ![missing](docs/missing.png).";
    say(
        &script,
        [
            ProviderEvent::AgentMessageStarted,
            ProviderEvent::AgentMessageDelta {
                content: content.to_owned(),
            },
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
    );

    // Wait for the Server to read and publish MessagePicturesRead on the Agent Message.
    let (agent_row, inline_id, tile_id) = served.until(
        "the Server publishes MessagePicturesRead for the completed Agent Message",
        |rt| {
            let snapshot = rt.state.model.open().snapshot()?;
            let message = snapshot.messages.iter().find(|m| {
                m.role == shaman::protocol::MessageRole::Agent && m.pictures.len() == 3
            })?;
            let inline_id = message
                .pictures
                .iter()
                .find(|p| p.name() == "docs/inline.png")?
                .kept()?
                .id
                .clone();
            let tile_id = message
                .pictures
                .iter()
                .find(|p| p.name() == "docs/tile.png")?
                .kept()?
                .id
                .clone();
            Some((
                shaman_client_model::transcript::UnitKey::Message(message.id).to_string(),
                inline_id,
                tile_id,
            ))
        },
    );

    // Remove the original files from disk to confirm the desktop app reads bytes only from the Server.
    std::fs::remove_file(&inline_path).expect("remove inline.png");
    std::fs::remove_file(&tile_path).expect("remove tile.png");

    // Wait until the desktop window fetches both pictures from the real Server and decodes them.
    served.until(
        "both pictures are fetched from the Server and decoded",
        |rt| {
            let inline_ready = rt
                .state
                .pictures
                .image_for(&inline_id)
                .is_some_and(|img| img.is_ready() && img.error().is_none());
            let tile_ready = rt
                .state
                .pictures
                .image_for(&tile_id)
                .is_some_and(|img| img.is_ready() && img.error().is_none());
            (inline_ready && tile_ready).then_some(())
        },
    );

    let inline_key = crate::pictures::inline_image_key(&agent_row, 0);
    let missing_key = crate::pictures::inline_image_key(&agent_row, 1);
    let tile_key = crate::pictures::message_tile_key(&agent_row, 0);
    assert_eq!(crate::testing::rect(&served.rt, &inline_key).w, 200.0);
    assert_eq!(
        crate::testing::rect(&served.rt, &tile_key).w,
        crate::pictures::TILE_ALONE_WIDTH
    );
    assert_eq!(
        crate::testing::said_by(&served.rt, &missing_key).as_deref(),
        Some("Picture not found")
    );

    // Press the inline image to open the full-window viewer and step to the tile.
    press(&mut served.rt, &inline_key);
    assert!(served.rt.state.viewer_open());
    assert_eq!(
        text_of(&served.rt, crate::pictures::VIEWER_PILL_TEXT_KEY),
        "Inline chart · 1 of 2"
    );
    served.rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    assert_eq!(
        text_of(&served.rt, crate::pictures::VIEWER_PILL_TEXT_KEY),
        "tile.png · 2 of 2"
    );
    served.rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    assert!(!served.rt.state.viewer_open());

    served.close();
    drop(server);
}

#[test]
fn landing_posture_begins_session_and_meets_refusal_on_real_server() {
    use shaman::protocol::{
        ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode, SessionApprovalPosture,
    };

    let tokio = runtime();
    let server = tokio.block_on(TestServer::start_claude("desktop-landing-posture"));
    let (mut served, _holder) = on_its_landing(&server);

    // Wait for the real Server's Claude catalog to arrive so the Landing reading shows its Setting ("Auto").
    served.until("Claude catalog arrives on Landing", |rt| {
        (find(rt, "composer-agent-posture").is_some()
            && text_of(rt, "composer-agent-posture") == "Auto")
            .then_some(())
    });

    // 1. Open Model Picker, pick "Accept edits" (override), press "Use", and submit a Prompt.
    press(&mut served.rt, "composer-agent-reading");
    served.until("Model Picker opens with Claude posture rows", |rt| {
        find(rt, "model-picker-posture-row-0-1")
    });
    press(&mut served.rt, "model-picker-posture-row-0-1");
    served.rt.frame(0.0);
    press(&mut served.rt, "model-picker-use");
    served.rt.frame(0.0);
    assert!(!served.rt.state.model.model_picker().is_open());
    assert_eq!(
        text_of(&served.rt, "composer-agent-posture"),
        "Accept edits"
    );

    served.rt.key(KeyEvent {
        key: Key::Text("Begin under accept edits".to_owned()),
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.rt.frame(0.0);

    // Provisional Session names the chosen posture and its reading takes no press.
    assert!(served.rt.state.model.provisional().is_some());
    assert_eq!(
        text_of(&served.rt, "composer-agent-posture"),
        "Accept edits"
    );
    let reading_disabled = served
        .rt
        .accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some("composer-agent-reading"))
        .is_some_and(|(_, node)| node.is_disabled());
    assert!(
        reading_disabled,
        "Provisional Session's posture reading must be disabled until the Session arrives"
    );

    // Real Server creates the Session under the pinned AcceptEdits override!
    let accept_edits = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };
    let created_posture: SessionApprovalPosture = served.until(
        "Session opens with pinned AcceptEdits posture from real Server",
        |rt| {
            let snap = rt.state.model.open().snapshot()?;
            snap.session
                .approval_posture
                .clone()
                .filter(|p| p.pinned && p.value == accept_edits)
        },
    );
    assert_eq!(created_posture.value, accept_edits);
    assert!(created_posture.pinned);
    assert_eq!(server.started_postures(), vec![Some(accept_edits)]);

    // Returning to Landing shows the override was spent (back to following Claude's Setting).
    served.rt.update(|w, _| w.new_session());
    served.rt.frame(0.0);
    assert_eq!(served.rt.state.model.landing_approval_posture(), None);
    assert_eq!(text_of(&served.rt, "composer-agent-posture"), "Auto");

    // 2. Picking the very value the Setting gives (Auto / "Auto") still pins it!
    press(&mut served.rt, "composer-agent-reading");
    served.until("Model Picker reopens on Landing", |rt| {
        find(rt, "model-picker-posture-row-0-4")
    });
    press(&mut served.rt, "model-picker-posture-row-0-4");
    served.rt.frame(0.0);
    press(&mut served.rt, "model-picker-use");
    served.rt.frame(0.0);
    let setting_posture = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::Auto,
    };
    assert_eq!(
        served.rt.state.model.landing_approval_posture(),
        Some(setting_posture.clone())
    );
    served.rt.key(KeyEvent {
        key: Key::Text("Pin setting value".to_owned()),
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    let pinned_default = served.until(
        "Session created under Setting's own value is still pinned",
        |rt| {
            let snap = rt.state.model.open().snapshot()?;
            snap.session
                .approval_posture
                .clone()
                .filter(|p| p.pinned && p.value == setting_posture)
        },
    );
    assert!(pinned_default.pinned);

    // 2b. Returning to Landing without choosing an override follows the Setting (`pinned == false`).
    served.rt.update(|w, _| w.new_session());
    served.rt.frame(0.0);
    assert_eq!(served.rt.state.model.landing_approval_posture(), None);
    served.rt.key(KeyEvent {
        key: Key::Text("Follow setting posture".to_owned()),
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    let followed_setting = served.until(
        "Session created without Landing override follows Setting unpinned",
        |rt| {
            let snap = rt.state.model.open().snapshot()?;
            snap.session
                .approval_posture
                .clone()
                .filter(|p| !p.pinned && p.value == setting_posture)
        },
    );
    assert!(!followed_setting.pinned);

    // 3. Return to Landing and meet a real Server refusal (cross-Provider posture refused with 409).
    served.rt.update(|w, _| w.new_session());
    served.rt.frame(0.0);
    let refused_posture = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    };
    served.rt.update({
        let refused_posture = refused_posture.clone();
        move |w, _| {
            w.model.set_landing_approval_posture(Some(refused_posture));
        }
    });
    served.rt.frame(0.0);
    served.rt.key(KeyEvent {
        key: Key::Text("Refused cross-provider posture".to_owned()),
        mods: Mods::default(),
    });
    served.rt.frame(0.0);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.rt.frame(0.0);

    let first_error = served.until(
        "Provisional Session shows real Server's refusal reason",
        |rt| find(rt, "provisional-error").map(|_| text_of(rt, "provisional-error")),
    );
    assert!(
        first_error.contains("Approval posture belongs to another provider"),
        "expected Server's refusal reason on Provisional Session row, got: {first_error}"
    );
    assert!(find(&served.rt, "provisional-retry").is_some());

    // Pressing "Try again" sends the exact same Prompt and posture to the real Server and meets the refusal again!
    press(&mut served.rt, "provisional-retry");
    served.rt.frame(0.0);
    assert!(
        find(&served.rt, "provisional-error").is_none(),
        "retrying clears the refusal row while the new attempt is in flight"
    );
    let retried_error = served.until(
        "retried attempt with same Prompt and posture meets the real Server's refusal again",
        |rt| find(rt, "provisional-error").map(|_| text_of(rt, "provisional-error")),
    );
    assert!(
        retried_error.contains("Approval posture belongs to another provider"),
        "retry sent the same posture and met the same refusal: {retried_error}"
    );
    assert_eq!(
        served.rt.state.model.landing_approval_posture(),
        Some(refused_posture),
        "refused posture stays held on the Landing"
    );

    served.close();
    drop(server);
}

#[test]
fn changing_and_resetting_a_setting_round_trips_through_the_server_and_updates_the_sidebar() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-settings"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let ws = workspace(&holder);

    let session = tokio.block_on(server.begin(&ws, "Settings round trip"));
    let mut served = Served::on(&server);

    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    served.until("the Session is listed", |rt| find(rt, &row));
    let height_detailed = crate::testing::rect(&served.rt, &row).h;

    // Open the settings view via the Sidebar foot gear and switch `sidebar.rowDensity` to Compact.
    press(&mut served.rt, crate::settings::GEAR_BUTTON_KEY);
    assert!(served.rt.state.settings.is_open());

    let compact_segment = crate::settings::row_segment_key("sidebar.rowDensity", 2);
    press(&mut served.rt, &compact_segment);

    served.until("the Server commits sidebar.rowDensity = compact", |rt| {
        (rt.state.model.settings().sidebar.row_density
            == shaman_protocol::SidebarRowDensity::Compact)
            .then_some(())
    });
    assert!(
        find(
            &served.rt,
            &crate::settings::row_dot_key("sidebar.rowDensity")
        )
        .is_some()
    );
    let reset_key = crate::settings::row_reset_key("sidebar.rowDensity");
    assert!(find(&served.rt, &reset_key).is_some());
    let height_compact = crate::testing::rect(&served.rt, &row).h;
    assert!(
        height_compact < height_detailed,
        "changing sidebar.rowDensity to compact should shrink the Sidebar row behind the sheet ({height_compact} vs {height_detailed})"
    );

    // Press Reset and verify the pin is removed on the Server and the Sidebar row returns to detailed.
    press(&mut served.rt, &reset_key);
    served.until("the Server removes the sidebar.rowDensity pin", |rt| {
        (rt.state.model.settings().sidebar.row_density
            == shaman_protocol::SidebarRowDensity::Detailed)
            .then_some(())
    });
    assert!(
        find(
            &served.rt,
            &crate::settings::row_dot_key("sidebar.rowDensity")
        )
        .is_none()
    );
    assert!(find(&served.rt, &reset_key).is_none());
    assert_eq!(crate::testing::rect(&served.rt, &row).h, height_detailed);

    served.close();
    drop(server);
}

#[test]
fn renaming_choosing_icon_and_deleting_a_session_round_trip_through_the_server() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-e17-dialogs"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let ws = workspace(&holder);

    let session_id = tokio.block_on(server.begin(&ws, "Original title"));
    let mut served = Served::on(&server);

    let session_ref = SessionReference::new(Default::default(), session_id);
    let row = crate::sessions::key_of(&session_ref);
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });

    // 1. Rename via pressing the band's Title, typing a new Title, and pressing Return.
    press(&mut served.rt, "band-title");
    served.until("Rename dialog opens", |rt| find(rt, "rename-dialog"));
    served.rt.update(|w, _| {
        w.dialogs.rename_edit = rune::TextEdit::new("Renamed live");
        w.dialogs.rename_edit.focused = true;
        w.dialogs.rename.set_text("Renamed live");
    });
    served.rt.frame(1.0 / 60.0);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.until("Rename commits and updates band Title", |rt| {
        (find(rt, "rename-dialog").is_none() && text_of(rt, "band-title") == "Renamed live")
            .then_some(())
    });

    // 2. Choose an Icon via the row's menu and verify the band displays it.
    let (rx, ry) = served.rt.find(&row).expect("row position");
    served.rt.secondary_down(rx, ry);
    served.rt.secondary_up(rx, ry);
    served.pump();
    press(&mut served.rt, "row-menu-icon");
    served.until("Icon Picker opens", |rt| find(rt, "icon-picker-dialog"));
    press(&mut served.rt, &crate::dialogs::icon::cell_key("md-bug"));
    let bug_glyph = shaman_icons::glyph("md-bug").unwrap().to_string();
    served.until("Icon update lands on band-icon", |rt| {
        find(rt, "band-icon")
            .filter(|_| text_of(rt, "band-icon") == bug_glyph)
            .map(|_| ())
    });

    // 3. While the initial Turn is still Working, Delete is dimmed and opens no dialog.
    let script = served.until("the Session's Provider starts", |_| server.script());
    served.until("Session reads as Working", |rt| {
        rt.state.model.open_session_is_working().then_some(())
    });
    served.rt.update(|w, _| {
        w.open_palette();
    });
    served.pump();
    press(
        &mut served.rt,
        &crate::palette::palette_row_key(
            shaman_client_model::commands::SemanticCommandId::SessionDelete,
        ),
    );
    served.pump();
    assert!(
        find(&served.rt, "delete-dialog").is_none(),
        "Delete never opens while the Session is Working"
    );
    served.rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    served.pump();

    // Once the Turn completes, Delete opens the confirm dialog and removes the Session on the Server.
    say(&script, [ProviderEvent::TurnCompleted {}]);
    served.until("the Turn settles idle", |rt| {
        (!rt.state.model.open_session_is_working()).then_some(())
    });
    served.rt.update(|w, _| {
        w.open_palette();
    });
    served.pump();
    press(
        &mut served.rt,
        &crate::palette::palette_row_key(
            shaman_client_model::commands::SemanticCommandId::SessionDelete,
        ),
    );
    served.until("Delete confirm dialog opens", |rt| {
        find(rt, "delete-dialog")
    });
    assert!(text_of(&served.rt, "delete-dialog-prompt").contains("Renamed live"));
    served.rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    served.rt.frame(1.0 / 60.0);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.until("Session is deleted and window returns to Landing", |rt| {
        (find(rt, "delete-dialog").is_none()
            && find(rt, &row).is_none()
            && rt.state.model.open().route().is_none())
        .then_some(())
    });

    served.close();
    drop(server);
}

#[test]
fn dropped_picture_uploads_to_server_submits_with_thumbnail_and_opens_viewer() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-e4-attach-upload"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let ws = workspace(&holder);

    let session_id = tokio.block_on(server.begin(&ws, "Start session"));
    let mut served = Served::on(&server);

    let session_ref = SessionReference::new(Default::default(), session_id);
    let row = crate::sessions::key_of(&session_ref);
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });

    // Complete initial Turn so the Session is idle and ready for our Prompt.
    let script = served.until("the Session's Provider starts", |_| server.script());
    say(&script, [ProviderEvent::TurnCompleted {}]);
    served.until("the initial Turn completes", |rt| {
        (!rt.state.model.open_session_is_working()).then_some(())
    });

    // Drop a real PNG file from disk onto the main view.
    let png_path = holder.path().join("diagram.png");
    let png = crate::pictures::assets::solid_png(40, 30, [50, 140, 220]);
    std::fs::write(&png_path, &png).expect("write PNG file");
    let main_center = served.rt.find("main").expect("main view exists");
    served.rt.drop_files(vec![png_path], Some(main_center));
    served.pump();

    assert!(
        find(&served.rt, crate::composer::attachments::TRAY_KEY).is_some(),
        "attachment tray appears at once"
    );

    // Wait for the real Server to store the Attachment and promote the pill to `[Image 1]`.
    served.until("upload settles on the real Server", |rt| {
        (rt.state.composer.text == "[Image 1] " && !rt.state.has_uploading_attachments_in_view())
            .then_some(())
    });

    // Submit the Prompt with the Attachment.
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.pump();

    // Wait for the User Message carrying the Attachment to render its thumbnail tile in its bubble.
    let tile_key = served.until("sent Prompt bubble renders Attachment thumbnail", |rt| {
        let snapshot = rt.state.model.open().snapshot()?;
        let msg = snapshot
            .messages
            .iter()
            .rev()
            .find(|m| !m.attachments.is_empty())?;
        let row_key = shaman_client_model::transcript::UnitKey::Message(msg.id).to_string();
        let key = crate::pictures::attachment_tile_key(&row_key, 0);
        find(rt, &key).map(|_| key)
    });

    assert_eq!(
        crate::testing::element(&served.rt, &tile_key).rect[2],
        crate::pictures::TILE_ALONE_WIDTH
    );

    // Pressing the thumbnail opens the full-window Picture Viewer.
    press(&mut served.rt, &tile_key);
    served.until("Picture Viewer opens for the sent Attachment", |rt| {
        find(rt, crate::pictures::VIEWER_SCRIM_KEY)
            .and_then(|_| find(rt, crate::pictures::VIEWER_IMAGE_KEY))
            .map(|_| ())
    });

    served.close();
    drop(server);
}

#[test]
fn failed_attachment_upload_against_server_removes_pill_and_tray_and_reports_refusal() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-e4-attach-fail"));
    let holder = tempfile::tempdir().expect("a directory for the Workspace");
    let ws = workspace(&holder);

    let session_id = tokio.block_on(server.begin(&ws, "Start session"));
    let mut served = Served::on(&server);

    let session_ref = SessionReference::new(Default::default(), session_id);
    let row = crate::sessions::key_of(&session_ref);
    served.until("the Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("the Session opens", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });

    // Drop a file carrying PNG magic bytes but a truncated/malformed header so the real Server refuses it.
    let bad_png_path = holder.path().join("corrupt.png");
    std::fs::write(&bad_png_path, b"\x89PNG\r\n\x1a\nCORRUPT").expect("write malformed PNG");
    let main_center = served.rt.find("main").expect("main view exists");
    served.rt.drop_files(vec![bad_png_path], Some(main_center));
    // Draw without landing anything, as the Server may already have refused it.
    served.rt.frame(1.0 / 60.0);

    assert!(
        find(&served.rt, crate::composer::attachments::TRAY_KEY).is_some(),
        "uploading tile appears at once before Server refuses"
    );

    // Real Server refuses the malformed PNG -> pill & tray are removed and refusal wording shows on composer line.
    served.until("failed upload removes pill/tray and says why", |rt| {
        let line = crate::testing::said_by(rt, "composer-line")?;
        (rt.state.composer.text.is_empty()
            && find(rt, crate::composer::attachments::TRAY_KEY).is_none()
            && line.contains("PNG")
            && line.contains("header"))
        .then_some(())
    });

    served.close();
    drop(server);
}
