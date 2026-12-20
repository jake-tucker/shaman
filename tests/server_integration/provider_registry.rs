//! The Providers a Server hosts change while it runs (ADR-0091): a Provider
//! defined by hand, installed, or found is attached and detached live, the
//! first of Manual > Registry > Auto-detected shadowing the rest; an edit
//! lets a Turn at work drain on the runtime it began on; a removal waits for
//! every Session on it to settle; and a removed Provider's Sessions stay to be
//! read and deleted.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use shaman::{
    managed_client::{
        ManagedClient, ManagedClientConfig, ManagedEvent, ProviderRefusal, ProviderRefusalKind,
    },
    protocol::{
        AcpLaunch, AcpProviderPin, AdmitPromptRequest, AgentId, AgentIdentity, AgentSelection,
        CreateSessionRequest, ExecutionDirectory, InitialPrompt, ManualAcpProvider,
        ModelAvailability, ModelDescriptor, ModelId, PromptDelivery, PromptId, ProviderId,
        ProviderSource, SessionError, SessionErrorCode, SessionId, SessionSnapshot,
        SettingMutation, TurnStatus,
    },
    provider::{AcpProvider, AcpRuntimeFactory, ProviderEvent, ProviderRegistry, ProviderRuntime},
    server::{ServerConfig, ServerTimings},
};
use tokio::time::{Duration, timeout};

use crate::support::{
    PROGRESS_DEADLINE,
    provider::{ControlledProvider, ControlledProviderRuntime},
};

const MODEL: &str = "agent-model";

fn model(provider: &ProviderId) -> ModelDescriptor {
    ModelDescriptor {
        provider: provider.clone(),
        id: ModelId::new(MODEL),
        display_name: "Agent model".into(),
        description: String::new(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: Vec::new(),
        details: Default::default(),
    }
}

/// Every runtime the registry launched for an ACP Provider, in order: what it
/// was launched as, the runtime, and the controller driving it.
type Launches = Arc<
    Mutex<
        Vec<(
            AcpProvider,
            Arc<ControlledProviderRuntime>,
            Option<ControlledProvider>,
        )>,
    >,
>;

/// A registry hosting one fixed Provider, whose ACP Providers each run on a
/// controlled runtime the test drives.
fn registry() -> (ProviderRegistry, Launches) {
    let launches: Launches = Arc::default();
    let factory: AcpRuntimeFactory = {
        let launches = launches.clone();
        Arc::new(move |provider: AcpProvider| {
            let id = provider.id().clone();
            let (runtime, controller) =
                ControlledProvider::with_provider(id.clone(), vec![model(&id)]);
            runtime.declare_acp(provider.source(), provider.display_name());
            launches
                .lock()
                .unwrap()
                .push((provider, runtime.clone(), Some(controller)));
            runtime as Arc<dyn ProviderRuntime>
        })
    };
    let (fixed, _) = ControlledProvider::new();
    (
        ProviderRegistry::launching_acp_with(vec![fixed], factory),
        launches,
    )
}

/// The controller of the `index`th runtime launched.
fn controller(launches: &Launches, index: usize) -> ControlledProvider {
    launches.lock().unwrap()[index]
        .2
        .take()
        .expect("each controller is taken once")
}

/// The `index`th runtime launched.
fn runtime(launches: &Launches, index: usize) -> Arc<ControlledProviderRuntime> {
    launches.lock().unwrap()[index].1.clone()
}

fn launched(launches: &Launches) -> Vec<(String, ProviderSource, String)> {
    launches
        .lock()
        .unwrap()
        .iter()
        .map(|(provider, _, _)| {
            (
                provider.id().to_string(),
                provider.source(),
                provider.display_name().to_owned(),
            )
        })
        .collect()
}

struct Running {
    _state_dir: tempfile::TempDir,
    _config_dir: tempfile::TempDir,
    workspace: tempfile::TempDir,
    server: shaman::server::RunningServer,
    client: ManagedClient,
}

async fn spawn(registry: ProviderRegistry, channel: &str) -> Running {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let workspace = tempfile::tempdir().expect("create a Workspace");
    let server = shaman::server::spawn_with_registry_and_timings(
        ServerConfig::new(state_dir.path(), channel)
            .expect("configure server")
            .with_config_dir(config_dir.path()),
        registry,
        ServerTimings::default(),
    )
    .await
    .expect("spawn server");
    crate::support::mark_onboarded(server.descriptor()).await;
    let client = attach(state_dir.path(), channel).await;
    Running {
        _state_dir: state_dir,
        _config_dir: config_dir,
        workspace,
        server,
        client,
    }
}

async fn attach(state_dir: &Path, channel: &str) -> ManagedClient {
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir, channel).expect("configure managed client"),
    )
    .await
    .expect("connect managed client");
    assert!(matches!(
        client.next().await,
        Some(ManagedEvent::Connecting)
    ));
    assert!(matches!(
        client.next().await,
        Some(ManagedEvent::Connected(_))
    ));
    client
}

fn defined(command: &str) -> AcpLaunch {
    let root = if cfg!(windows) {
        r"C:\agents"
    } else {
        "/opt/agents"
    };
    AcpLaunch {
        command: Path::new(root).join(command).display().to_string(),
        args: vec!["--acp".to_owned()],
        env: Default::default(),
    }
}

async fn define(client: &ManagedClient, provider: &str, launch: Option<AcpLaunch>) {
    client
        .mutate_setting(SettingMutation::ProviderAcp {
            provider: ProviderId::new(provider),
            pin: AcpProviderPin::Launch(launch),
        })
        .await
        .expect("change a provider's definition");
}

async fn catalogued(client: &ManagedClient) -> Vec<String> {
    client
        .list_models()
        .await
        .expect("list the Model Catalog")
        .providers
        .into_iter()
        .map(|provider| provider.provider.to_string())
        .collect()
}

async fn catalog_names(client: &ManagedClient) -> HashMap<String, String> {
    client
        .list_models()
        .await
        .expect("list the Model Catalog")
        .providers
        .into_iter()
        .map(|provider| (provider.provider.to_string(), provider.display_name))
        .collect()
}

async fn begin(running: &Running, provider: &str) -> SessionId {
    running
        .client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection(provider)),
            execution_directory: ExecutionDirectory {
                path: running.workspace.path().to_owned(),
            },
            prompt: prompt("Begin"),
            approval_posture: None,
        })
        .await
        .expect("create a Session")
        .session
        .id
}

fn selection(provider: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new(MODEL),
        options: Vec::new(),
    }
}

fn identity(provider: &str) -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new(provider),
        selection: selection(provider),
    }
}

fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

async fn admit(client: &ManagedClient, session: SessionId, text: &str) {
    client
        .admit_prompt(
            session,
            AdmitPromptRequest {
                prompt: prompt(text),
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("admit a Prompt");
}

/// The Session once `settled` holds of it.
async fn read_until(
    client: &ManagedClient,
    session: SessionId,
    settled: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = client
                .read_session(session)
                .await
                .expect("read the Session");
            if settled(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the Session settles as expected")
}

fn turns_settled(snapshot: &SessionSnapshot, count: usize) -> bool {
    snapshot.turns.len() == count && snapshot.turns.iter().all(|turn| turn.status.is_terminal())
}

#[tokio::test]
async fn a_provider_defined_by_hand_attaches_live_and_detaches_when_its_definition_goes() {
    let (registry, launches) = registry();
    let running = spawn(registry, "registry-attach-detach").await;
    assert_eq!(catalogued(&running.client).await, ["controlled"]);

    define(&running.client, "zeta", Some(defined("zeta"))).await;
    define(&running.client, "my-agent", Some(defined("my-agent"))).await;
    assert_eq!(
        catalogued(&running.client).await,
        ["controlled", "my-agent", "zeta"],
        "the fixed Provider first, then each ACP Provider by ID"
    );
    running
        .client
        .mutate_setting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("my-agent"),
            pin: AcpProviderPin::DisplayName(Some("My Agent".to_owned())),
        })
        .await
        .expect("name the provider");
    let names = catalog_names(&running.client).await;
    assert_eq!(names["my-agent"], "My Agent");
    assert_eq!(
        names["zeta"], "zeta",
        "a provider named nowhere goes by its ID"
    );

    define(&running.client, "zeta", None).await;
    assert_eq!(
        catalogued(&running.client).await,
        ["controlled", "my-agent"]
    );
    assert_eq!(
        launched(&launches)
            .into_iter()
            .map(|(id, source, _)| (id, source))
            .collect::<Vec<_>>(),
        [
            ("zeta".to_owned(), ProviderSource::Manual),
            ("my-agent".to_owned(), ProviderSource::Manual),
        ],
        "renaming my-agent relaunched nothing, nor did removing zeta"
    );

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_definition_by_hand_shadows_an_install_and_one_merely_found_is_listed_once_on() {
    let (registry, launches) = registry();
    let running = spawn(registry.clone(), "registry-precedence").await;

    registry.offer(AcpProvider::new(
        ProviderId::new("found"),
        ProviderSource::AutoDetected,
        "Found",
        "found",
    ));
    assert_eq!(
        catalogued(&running.client).await,
        ["controlled"],
        "a provider merely found is no client's until the user turns it on"
    );
    running
        .client
        .mutate_setting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("found"),
            pin: AcpProviderPin::Enabled(Some(true)),
        })
        .await
        .expect("turn the found provider on");
    assert_eq!(catalogued(&running.client).await, ["controlled", "found"]);

    registry.offer(AcpProvider::new(
        ProviderId::new("gemini"),
        ProviderSource::Registry,
        "Gemini CLI",
        "gemini",
    ));
    define(&running.client, "gemini", Some(defined("gemini"))).await;
    assert_eq!(
        catalog_names(&running.client).await["gemini"],
        "Gemini CLI",
        "a definition by hand names nothing, so it goes by the install's name"
    );
    define(&running.client, "gemini", None).await;
    assert_eq!(
        launched(&launches)
            .into_iter()
            .filter(|(id, _, _)| id == "gemini")
            .map(|(_, source, name)| (source, name))
            .collect::<Vec<_>>(),
        [
            (ProviderSource::Registry, "Gemini CLI".to_owned()),
            (ProviderSource::Manual, "gemini".to_owned()),
            (ProviderSource::Registry, "Gemini CLI".to_owned()),
        ],
        "the definition by hand shadowed the install, which ran again once it went"
    );
    assert_eq!(
        catalogued(&running.client).await,
        ["controlled", "found", "gemini"]
    );

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_edit_drains_the_working_turn_then_the_next_turn_starts_on_the_edited_provider() {
    let (registry, launches) = registry();
    let mut let_go = registry.subscribe_let_go();
    let running = spawn(registry, "registry-live-edit").await;
    define(&running.client, "my-agent", Some(defined("my-agent"))).await;

    let session = begin(&running, "my-agent").await;
    let mut first = controller(&launches, 0)
        .next_start()
        .await
        .succeed(identity("my-agent"));
    first.next_turn().await.succeed();
    read_until(&running.client, session, |snapshot| {
        snapshot.session.working_since.is_some()
    })
    .await;

    define(&running.client, "my-agent", Some(defined("my-agent-v2"))).await;
    assert_eq!(
        launched(&launches).len(),
        2,
        "the edit launched a fresh runtime"
    );
    assert!(
        !first.was_shut_down(),
        "the Turn at work drains on the process it began on"
    );

    first.emit(ProviderEvent::TurnCompleted);
    // Once it settled, nothing holds that process.
    timeout(PROGRESS_DEADLINE, first.next_shutdown())
        .await
        .expect("the drained Session lets its process go");
    timeout(PROGRESS_DEADLINE, let_go.changed())
        .await
        .expect("and with nothing left on it, the retired runtime is stopped")
        .expect("the registry stands");
    read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 1)
    })
    .await;

    admit(&running.client, session, "Continue").await;
    let mut edited = controller(&launches, 1);
    let start = timeout(PROGRESS_DEADLINE, edited.next_start())
        .await
        .expect("the next Turn starts on the edited provider");
    let mut second = start.succeed(identity("my-agent"));
    second.next_turn().await.succeed();
    second.emit(ProviderEvent::TurnCompleted);
    read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 2)
    })
    .await;

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn an_edit_stops_an_idle_process_at_once_and_lists_models_on_the_edited_provider() {
    let (registry, launches) = registry();
    let running = spawn(registry, "registry-idle-edit").await;
    define(&running.client, "my-agent", Some(defined("my-agent"))).await;

    let session = begin(&running, "my-agent").await;
    let mut first = controller(&launches, 0)
        .next_start()
        .await
        .succeed(identity("my-agent"));
    first.next_turn().await.succeed();
    first.emit(ProviderEvent::TurnCompleted);
    read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 1)
    })
    .await;
    assert!(!first.was_shut_down(), "an idle Session keeps its process");

    define(&running.client, "my-agent", Some(defined("my-agent-v2"))).await;

    timeout(PROGRESS_DEADLINE, first.next_shutdown())
        .await
        .expect("the edit stops the idle process at once");
    let edited = runtime(&launches, 1);
    timeout(PROGRESS_DEADLINE, async {
        while edited.model_discoveries() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the edited provider is asked for its Models");
    assert!(
        catalogued(&running.client)
            .await
            .contains(&"my-agent".to_owned()),
        "and listed still"
    );

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_prompt_queued_behind_a_draining_turn_runs_on_the_runtime_it_drains_on() {
    let (registry, launches) = registry();
    let running = spawn(registry, "registry-queued-drain").await;
    define(&running.client, "my-agent", Some(defined("my-agent"))).await;

    let session = begin(&running, "my-agent").await;
    let mut first = controller(&launches, 0)
        .next_start()
        .await
        .succeed(identity("my-agent"));
    first.next_turn().await.succeed();
    read_until(&running.client, session, |snapshot| {
        snapshot.session.working_since.is_some()
    })
    .await;

    define(&running.client, "my-agent", Some(defined("my-agent-v2"))).await;
    admit(&running.client, session, "Queued behind the drain").await;
    first.emit(ProviderEvent::TurnCompleted);

    let queued = timeout(PROGRESS_DEADLINE, first.next_turn())
        .await
        .expect("the queued Prompt runs on the process the Turn drained on");
    queued.succeed();
    first.emit(ProviderEvent::TurnCompleted);
    timeout(PROGRESS_DEADLINE, first.next_shutdown())
        .await
        .expect("then that process goes");
    read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 2)
    })
    .await;

    admit(&running.client, session, "After the drain").await;
    let mut edited = controller(&launches, 1);
    let mut second = timeout(PROGRESS_DEADLINE, edited.next_start())
        .await
        .expect("the Turn after it starts on the edited provider")
        .succeed(identity("my-agent"));
    second.next_turn().await.succeed();
    second.emit(ProviderEvent::TurnCompleted);
    read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 3)
    })
    .await;

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_removal_waits_for_working_sessions_and_leaves_its_sessions_to_read_and_delete() {
    let (registry, launches) = registry();
    let running = spawn(registry, "registry-removal").await;
    define(&running.client, "my-agent", Some(defined("my-agent"))).await;

    let session = begin(&running, "my-agent").await;
    let mut provider_session = controller(&launches, 0)
        .next_start()
        .await
        .succeed(identity("my-agent"));
    provider_session.next_turn().await.succeed();
    read_until(&running.client, session, |snapshot| {
        snapshot.session.working_since.is_some()
    })
    .await;

    let refused = running
        .client
        .mutate_setting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("my-agent"),
            pin: AcpProviderPin::Launch(None),
        })
        .await
        .expect_err("a removal waits for the Turn at work");
    let refused = refused
        .downcast_ref::<SessionError>()
        .expect("the refusal is typed");
    assert_eq!(refused.code, SessionErrorCode::WorkingSession);
    assert_eq!(
        catalogued(&running.client).await,
        ["controlled", "my-agent"],
        "nothing was removed"
    );

    provider_session.emit(ProviderEvent::TurnCompleted);
    read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 1)
    })
    .await;
    define(&running.client, "my-agent", None).await;
    timeout(PROGRESS_DEADLINE, provider_session.next_shutdown())
        .await
        .expect("the idle Session lets its process go at once");
    assert_eq!(catalogued(&running.client).await, ["controlled"]);

    // Its history stays to be read, and a new Turn is refused for what it is.
    admit(&running.client, session, "Continue").await;
    let refused = read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 2)
    })
    .await;
    assert_eq!(refused.turns[1].status, TurnStatus::Failed);
    assert!(
        serde_json::to_string(&refused)
            .unwrap()
            .contains("`my-agent` is not hosted by this server"),
        "the Turn says why it failed"
    );
    assert_eq!(launched(&launches).len(), 1, "nothing was launched for it");

    running
        .client
        .delete_session(session)
        .await
        .expect("delete a removed provider's Session");
    assert!(running.client.read_session(session).await.is_err());

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

/// A Provider attached while the Server runs takes the posture of the kind
/// it is hosted as, though nothing hosted it as the Server started: an ACP
/// Provider defined by hand starts, runs and records its
/// `provider.<id>.permissions`, `ask` where nothing pins it, and the Model
/// Catalog lists that posture for it.
#[tokio::test]
async fn a_provider_attached_live_takes_the_posture_of_the_kind_it_is_hosted_as() {
    use shaman::protocol::{AcpPermissions, ApprovalPosture};
    let (registry, launches) = registry();
    let running = spawn(registry, "registry-live-posture").await;
    define(&running.client, "my-agent", Some(defined("my-agent"))).await;
    let posture = ApprovalPosture::Acp {
        provider_id: ProviderId::new("my-agent"),
        permissions: AcpPermissions::Ask,
    };
    let listed = running
        .client
        .list_models()
        .await
        .expect("list the Model Catalog")
        .providers
        .into_iter()
        .find(|provider| provider.provider == ProviderId::new("my-agent"))
        .expect("the attached provider is listed");
    assert_eq!(listed.approval_posture, Some(posture.clone()));

    let session = begin(&running, "my-agent").await;
    let start = controller(&launches, 0).next_start().await;
    assert_eq!(
        start.approval_posture(),
        Some(&posture),
        "it starts under its ACP posture"
    );
    let mut connected = start.succeed(identity("my-agent"));
    let turn = connected.next_turn().await;
    assert_eq!(turn.approval_posture(), Some(&posture));
    turn.succeed();
    connected.emit(ProviderEvent::TurnCompleted);
    let settled = read_until(&running.client, session, |snapshot| {
        turns_settled(snapshot, 1)
    })
    .await;
    assert_eq!(
        settled.session.approval_posture.map(|held| held.value),
        Some(posture),
        "and its Session records it"
    );

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}

/// A Client sets up the Providers of its own Server through the loopback
/// management API: it reads every Provider hosted, the one merely found and
/// never turned on included, defines one by hand over it, and takes that
/// definition away again, leaving what it shadowed and every other pin.
#[tokio::test]
async fn a_client_defines_a_provider_by_hand_over_one_found_and_takes_it_away_again() {
    let (registry, _launches) = registry();
    let running = spawn(registry.clone(), "registry-management").await;
    registry.offer(AcpProvider::new(
        ProviderId::new("found"),
        ProviderSource::AutoDetected,
        "Found",
        "found",
    ));
    let client = &running.client;

    let inventory = client
        .provider_inventory()
        .await
        .expect("read the inventory");
    let listed = inventory
        .providers
        .iter()
        .map(|entry| (entry.id.to_string(), entry.source, entry.enabled))
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            ("controlled".to_owned(), ProviderSource::Native, false),
            ("found".to_owned(), ProviderSource::AutoDetected, false),
        ],
        "one merely found is listed here, off, though no Model Catalog lists it"
    );
    assert_eq!(catalogued(client).await, ["controlled"]);

    let found = ProviderId::new("found");
    let entry = client
        .define_manual_provider(
            &found,
            &ManualAcpProvider {
                display_name: Some("My found".to_owned()),
                acp: defined("found"),
            },
        )
        .await
        .expect("define a provider by hand");
    assert_eq!(entry.provider.source, ProviderSource::Manual);
    assert_eq!(entry.provider.shadowed, [ProviderSource::AutoDetected]);
    assert_eq!(entry.provider.display_name, "My found");
    assert_eq!(entry.draining_sessions, 0, "nothing ran on it");
    assert_eq!(catalogued(client).await, ["controlled", "found"]);

    let refused = client
        .define_manual_provider(
            &found,
            &ManualAcpProvider {
                display_name: None,
                acp: AcpLaunch {
                    command: "./relative".to_owned(),
                    args: Vec::new(),
                    env: Default::default(),
                },
            },
        )
        .await
        .expect_err("a relative command is refused");
    let refused = refused
        .downcast_ref::<ProviderRefusal>()
        .expect("the refusal says its kind");
    assert_eq!(refused.kind, ProviderRefusalKind::Invalid);
    assert_eq!(
        refused.session_error().map(|error| error.code),
        Some(SessionErrorCode::InvalidCommand)
    );

    client
        .remove_manual_provider(&found)
        .await
        .expect("take the definition away");
    let entry = client
        .provider_inventory()
        .await
        .expect("read the inventory")
        .entry(&found)
        .cloned()
        .expect("what it shadowed is still found");
    assert_eq!(entry.source, ProviderSource::AutoDetected);
    assert!(entry.manual.is_none());
    assert_eq!(
        entry.display_name, "My found",
        "only the definition goes: the name the user pinned stays"
    );

    let refused = client
        .remove_manual_provider(&found)
        .await
        .expect_err("nothing is defined by hand any more");
    assert_eq!(
        refused
            .downcast_ref::<ProviderRefusal>()
            .map(|refused| refused.kind),
        Some(ProviderRefusalKind::NotFound),
        "{refused:#}"
    );

    drop(running.client);
    running.server.shutdown().await.expect("shut down server");
}
