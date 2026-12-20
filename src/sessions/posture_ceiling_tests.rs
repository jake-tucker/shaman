//! What a Peer asks of the Sessions here, and what its remote brokered
//! Subagents run, held to its Posture Ceiling as that stands under the
//! store's lock (ADR-0107).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::watch;

use super::{
    AdmitPromptError, AgentSelectionMutationError, ApprovalPostureMutationError, BrokeredLocation,
    BrokeredSpawn, CreateSessionError, DeliveredTurnStatus, PeerBeginning, PeerCeilings,
    PeerSelection, PeerSpawn, PromptMutationError, SessionStore, SteerSupport, StoreOutcome,
    TrailingCommandOutput, posture_tests::deferred_store,
};
use crate::{
    ansi::NormalizedText,
    protocol::{
        AdmitPromptRequest, AgentSelection, AgentSelectionOperationId, ApprovalPosture,
        ApprovalPostureApplication, Author, ClaudePermissionMode, CodexApprovalPolicy,
        CodexSandboxMode, CreateSessionRequest, EffectiveSettings, ExecutionDirectory,
        InheritedApprovalPosture, InitialPrompt, ModelId, Outlook, PeerCapability, PeerGrant,
        PostureCeiling, PromptDelivery, PromptId, ProviderId, RemoteParent, ResolvedWorkspace,
        SessionApprovalPosture, SessionId, SessionReference, SessionSnapshot, SettingsSnapshot,
        SpawnerForgeReach, UpdateAgentSelectionRequest, UpdateApprovalPostureRequest, Workspace,
    },
    provider::{Report, SidekickReport, SidekickReportSubject, SidekickTurnOutcome},
    storage::{RestoredSessions, StorageRepository, StorageWriter},
};

const PEER: &str = "laptop";

/// The Peers' ceilings, as a test edits them.
/// Each Peer's ceiling, and the Capabilities it holds, every one where none
/// are given it.
#[derive(Clone, Default)]
struct Ceilings(Arc<Mutex<HashMap<String, PeerGrant>>>);

impl Ceilings {
    fn set(&self, peer: &str, ceiling: PostureCeiling) {
        let mut held = self.0.lock().unwrap();
        let capabilities = held.get(peer).map_or_else(
            || PeerCapability::ALL.to_vec(),
            |grant| grant.capabilities().to_vec(),
        );
        held.insert(peer.to_owned(), PeerGrant::new(capabilities, ceiling));
    }

    fn hold(&self, peer: &str, capabilities: &[PeerCapability]) {
        let mut held = self.0.lock().unwrap();
        let ceiling = held
            .get(peer)
            .map_or(PostureCeiling::Unrestricted, PeerGrant::posture_ceiling);
        held.insert(
            peer.to_owned(),
            PeerGrant::new(capabilities.iter().copied(), ceiling),
        );
    }
}

impl PeerCeilings for Ceilings {
    fn posture_ceiling(&self, peer: &str) -> Option<PostureCeiling> {
        self.0
            .lock()
            .unwrap()
            .get(peer)
            .map(PeerGrant::posture_ceiling)
    }

    fn allows(&self, peer: &str, capability: PeerCapability) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(peer)
            .is_some_and(|grant| grant.allows(capability))
    }
}

/// A store holding [`PEER`] to a ceiling, and the Settings it reads.
struct Fixture {
    workspace: tempfile::TempDir,
    state: tempfile::TempDir,
    store: SessionStore,
    ceilings: Ceilings,
    settings: watch::Sender<SettingsSnapshot>,
    writer: StorageWriter,
}

impl Fixture {
    async fn holding(ceiling: PostureCeiling) -> Self {
        let state = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(state.path()).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let ceilings = Ceilings::default();
        ceilings.set(PEER, ceiling);
        let settings = watch::channel(SettingsSnapshot::default()).0;
        let store = SessionStore::new(
            RestoredSessions::default(),
            sink,
            Vec::new(),
            Default::default(),
        )
        .with_settings(settings.subscribe())
        .with_peer_ceilings(Arc::new(ceilings.clone()));
        Self {
            workspace: tempfile::tempdir().unwrap(),
            state,
            store,
            ceilings,
            settings,
            writer,
        }
    }

    /// Has Claude's Setting be `mode`, and every Session following it read so.
    fn claude_setting(&self, mode: ClaudePermissionMode) {
        self.settings
            .send_modify(|snapshot| snapshot.settings.provider.claude.permission_mode = mode);
        self.store.reconcile_approval_postures(&self.in_force());
    }

    fn in_force(&self) -> EffectiveSettings {
        self.settings.borrow().settings.clone()
    }

    fn request(&self, posture: Option<ApprovalPosture>) -> CreateSessionRequest {
        CreateSessionRequest {
            session_id: None,
            preparation_id: None,
            agent_selection: Some(claude_selection()),
            execution_directory: ExecutionDirectory {
                path: self.workspace.path().to_owned(),
            },
            prompt: asking("Map the seams"),
            approval_posture: posture,
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
        }
    }

    /// Begins a Session as [`PEER`] asks for it, or as the user here does.
    fn begin(
        &self,
        request: CreateSessionRequest,
        peer: Option<&str>,
        names_mode: bool,
    ) -> Result<StoreOutcome<SessionId>, CreateSessionError> {
        let path = crate::paths::canonical(self.workspace.path()).unwrap();
        self.store
            .create_in(
                request,
                ResolvedWorkspace::directory(path),
                Vec::new(),
                None,
                None,
                false,
                peer.map(|peer| PeerBeginning {
                    selection: PeerSelection { peer, names_mode },
                    provider: Some(ProviderId::new("claude")),
                }),
            )
            .map(|outcome| match outcome {
                StoreOutcome::Created(snapshot) => StoreOutcome::Created(snapshot.session.id),
                StoreOutcome::Existing(snapshot) => StoreOutcome::Existing(snapshot.session.id),
            })
    }

    /// A Session of the user's own here, pinned at `mode`.
    fn own(&self, mode: ClaudePermissionMode) -> SessionId {
        match self.begin(self.request(Some(claude(mode))), None, false) {
            Ok(StoreOutcome::Created(session_id)) => session_id,
            other => panic!("the Session begins: {other:?}"),
        }
    }

    fn prompt(&self, session_id: SessionId, peer: Option<&str>) -> Result<(), AdmitPromptError> {
        self.store
            .admit_asked_by(session_id, follow_up(), Vec::new(), None, peer)
            .map(|_| ())
    }

    fn posture(&self, session_id: SessionId) -> SessionApprovalPosture {
        self.store
            .snapshot(session_id)
            .unwrap()
            .session
            .approval_posture
            .expect("it holds a posture")
    }

    /// A remote brokered Subagent [`PEER`] spawns here on `provider`, its
    /// spawner there holding `spawner`.
    fn peers_subagent(&self, provider: &str, spawner: ApprovalPosture) -> SessionId {
        let session_id = SessionId::new();
        let parent = SessionId::new();
        self.store
            .spawn_peer_owned_subagent(
                PeerSpawn {
                    session_id,
                    remote_parent: RemoteParent {
                        peer_fingerprint: PEER.to_owned(),
                        peer_name: PEER.to_owned(),
                        parent_session_id: parent,
                        root_session_id: parent,
                        delegator_name: None,
                        subagent_name: None,
                        ancestor_depth: 1,
                        origin_max_depth: 4,
                        origin_max_concurrent: 1_000,
                        // Its spawner's own Server lets it read GitHub, and change nothing.
                        forge: Box::new(SpawnerForgeReach {
                            reads: true,
                            ..SpawnerForgeReach::default()
                        }),
                    },
                    selection: selection(provider),
                    name: "Researcher".to_owned(),
                    description: "Map the seams".to_owned(),
                    location: BrokeredLocation {
                        execution_directory: ExecutionDirectory {
                            path: self.workspace.path().to_owned(),
                        },
                        workspace: Workspace::directory(self.workspace.path().to_owned()),
                        checkout: None,
                    },
                    spawner_posture: Some(inherited(spawner)),
                },
                said("Map the seams."),
            )
            .expect("the Subagent is spawned");
        session_id
    }

    /// A brokered Subagent the Agent of `caller` spawns here on `provider`.
    fn beneath(&self, caller: SessionId, provider: &str) -> SessionId {
        self.store
            .spawn_brokered_subagent(
                caller,
                BrokeredSpawn {
                    selection: selection(provider),
                    name: "Reader".to_owned(),
                    description: "Read the tests".to_owned(),
                    delegation: said("Read the tests."),
                    location: None,
                },
            )
            .expect("the Subagent is spawned")
            .session_id
    }

    fn hold(&self) -> Vec<super::ApprovalPostureUpdate> {
        self.store.hold_to_ceilings(|_, _| true)
    }

    async fn close(self) {
        self.writer.shutdown().await.unwrap();
    }
}

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

fn codex(approval_policy: CodexApprovalPolicy, sandbox_mode: CodexSandboxMode) -> ApprovalPosture {
    ApprovalPosture::Codex {
        approval_policy,
        sandbox_mode,
    }
}

fn inherited(value: ApprovalPosture) -> InheritedApprovalPosture {
    InheritedApprovalPosture {
        value,
        pinned: false,
    }
}

fn selection(provider: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new("any"),
        options: Vec::new(),
    }
}

fn claude_selection() -> AgentSelection {
    selection("claude")
}

fn asking(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

fn follow_up() -> AdmitPromptRequest {
    AdmitPromptRequest {
        prompt: asking("Carry on"),
        delivery: PromptDelivery::Queue,
    }
}

fn said(text: &str) -> NormalizedText {
    NormalizedText {
        content: text.to_owned(),
        truncated: false,
    }
}

use ClaudePermissionMode::{AcceptEdits, Auto, BypassPermissions, Default as Ask, DontAsk};

/// A Session begun with no posture asked for takes its Provider's Setting
/// where the ceiling allows it, following it as ever, and otherwise the most
/// the ceiling allows, as an override no later change of the Setting moves.
#[tokio::test]
async fn a_session_begun_past_a_setting_the_ceiling_allows_is_pinned_at_the_ceiling() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    fixture.claude_setting(Auto);
    let Ok(StoreOutcome::Created(within)) = fixture.begin(fixture.request(None), Some(PEER), false)
    else {
        panic!("the Session begins");
    };
    fixture
        .store
        .reconcile_tree_approval_posture(within, &fixture.in_force());
    let follows = fixture.posture(within);
    assert_eq!((follows.value, follows.pinned), (claude(Auto), false));

    fixture.claude_setting(BypassPermissions);
    let request = fixture.request(None);
    let Ok(StoreOutcome::Created(held)) = fixture.begin(request.clone(), Some(PEER), false) else {
        panic!("the Session begins");
    };
    fixture
        .store
        .reconcile_tree_approval_posture(held, &fixture.in_force());
    let expected = SessionApprovalPosture {
        value: claude(AcceptEdits),
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    };
    assert_eq!(fixture.posture(held), expected);
    assert!(
        matches!(
            fixture.begin(request, Some(PEER), false),
            Ok(StoreOutcome::Existing(again)) if again == held
        ),
        "a retry asks for what it asked for, whatever it was held to"
    );

    fixture.claude_setting(DontAsk);
    fixture.claude_setting(BypassPermissions);
    assert_eq!(fixture.posture(held), expected, "no Setting moves it");
    assert_eq!(fixture.posture(within).value, claude(BypassPermissions));

    // The user here is held to nothing.
    let Ok(StoreOutcome::Created(users)) = fixture.begin(fixture.request(None), None, false) else {
        panic!("the Session begins");
    };
    fixture
        .store
        .reconcile_tree_approval_posture(users, &fixture.in_force());
    let users = fixture.posture(users);
    assert_eq!(
        (users.value, users.pinned),
        (claude(BypassPermissions), false)
    );
    fixture.close().await;
}

#[tokio::test]
async fn a_session_asked_to_begin_past_the_ceiling_is_not_begun() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let refused = fixture.begin(fixture.request(Some(claude(DontAsk))), Some(PEER), false);
    let Err(CreateSessionError::PastCeiling(past)) = refused else {
        panic!("it is refused: {refused:?}");
    };
    assert_eq!(past.ceiling, PostureCeiling::Routine);
    let mode = fixture.begin(fixture.request(None), Some(PEER), true);
    assert!(
        matches!(mode, Err(CreateSessionError::PastCeiling(_))),
        "{mode:?}"
    );
    let stranger = fixture.begin(
        fixture.request(Some(claude(AcceptEdits))),
        Some("a Peer enrolled no longer"),
        false,
    );
    assert!(
        matches!(&stranger, Err(CreateSessionError::PastCeiling(past)) if past.ceiling == PostureCeiling::Ask),
        "one whose ceiling is not known is held to the lowest: {stranger:?}"
    );
    assert!(fixture.store.list(None).is_empty(), "nothing is left of it");

    for (posture, names_mode) in [(Some(claude(AcceptEdits)), false), (None, false)] {
        assert!(
            fixture
                .begin(fixture.request(posture), Some(PEER), names_mode)
                .is_ok()
        );
    }
    fixture.ceilings.set(PEER, PostureCeiling::Unrestricted);
    assert!(
        fixture
            .begin(
                fixture.request(Some(claude(BypassPermissions))),
                Some(PEER),
                true
            )
            .is_ok()
    );
    fixture.close().await;
}

/// A Session past the ceiling takes no Prompt of the Peer's, is left as it
/// is, and works for the Peer again once brought down to it.
#[tokio::test]
async fn a_session_past_the_ceiling_works_for_the_peer_only_once_it_is_lowered() {
    let fixture = Fixture::holding(PostureCeiling::Contained).await;
    let session_id = fixture.own(BypassPermissions);
    let queued = follow_up();
    let prompt_id = queued.prompt.id;
    let first = fixture.store.snapshot(session_id).unwrap().prompts[0].id;
    let turn = fixture
        .store
        .deliver_prompt(session_id, first, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the Prompt begins a Turn")
        .turn_id;
    let provider = ProviderId::new("claude");
    fixture
        .store
        .record_running_posture(session_id, &provider, &fixture.in_force());
    fixture
        .store
        .admit(session_id, queued.clone(), Vec::new(), None)
        .expect("the user's own Prompt is taken");

    let refused = fixture.prompt(session_id, Some(PEER));
    assert!(
        matches!(&refused, Err(AdmitPromptError::PastCeiling(past)) if past.ceiling == PostureCeiling::Contained),
        "{refused:?}"
    );
    let promoted =
        fixture
            .store
            .promote_asked_by(session_id, prompt_id, SteerSupport::Supported, Some(PEER));
    assert!(matches!(
        promoted.err(),
        Some(PromptMutationError::PastCeiling(_))
    ));
    let snapshot = fixture.store.snapshot(session_id).unwrap();
    assert_eq!(snapshot.prompts.len(), 2, "nothing was added");
    assert_eq!(snapshot.prompts[1].delivery, PromptDelivery::Queue);
    assert_eq!(fixture.posture(session_id).value, claude(BypassPermissions));
    assert!(
        matches!(
            fixture
                .store
                .admit_asked_by(session_id, queued, Vec::new(), None, Some(PEER)),
            Ok(StoreOutcome::Existing(_))
        ),
        "a Prompt taken already is answered as it was"
    );

    let set = |posture| {
        fixture.store.apply_approval_posture_command(
            session_id,
            UpdateApprovalPostureRequest { posture },
            &fixture.in_force(),
            Some(PEER),
        )
    };
    fixture.claude_setting(BypassPermissions);
    for past in [Some(claude(BypassPermissions)), None] {
        assert!(
            matches!(
                set(past.clone()).err(),
                Some(ApprovalPostureMutationError::PastCeiling(_))
            ),
            "{past:?}"
        );
    }
    // Lowered, its Turn runs on past the ceiling for as long as its Provider
    // has not taken that: nothing joins it, nor waits behind it.
    let update = set(Some(claude(DontAsk)))
        .expect("the Peer may lower it")
        .update
        .expect("its Provider is owed it");
    let promote = || {
        fixture
            .store
            .promote_asked_by(session_id, prompt_id, SteerSupport::Supported, Some(PEER))
    };
    let steer = || {
        let request = AdmitPromptRequest {
            delivery: PromptDelivery::Steer,
            ..follow_up()
        };
        fixture
            .store
            .admit_asked_by(session_id, request, Vec::new(), None, Some(PEER))
    };
    for application in [
        ApprovalPostureApplication::Applying,
        ApprovalPostureApplication::Failed,
        ApprovalPostureApplication::NextTurn,
    ] {
        fixture
            .store
            .mark_approval_posture_application(&update, application);
        assert_eq!(fixture.posture(session_id).application, application);
        let refused = fixture.prompt(session_id, Some(PEER));
        let Err(AdmitPromptError::PastCeiling(past)) = refused else {
            panic!("{application:?}: {refused:?}");
        };
        assert!(past.to_string().contains("still working"), "{past}");
        assert!(matches!(steer(), Err(AdmitPromptError::PastCeiling(_))));
        assert!(matches!(
            promote().err(),
            Some(PromptMutationError::PastCeiling(_))
        ));
    }

    // Once that Turn is over, what comes next begins under the lower one, what
    // was queued before any of this among it.
    fixture
        .store
        .finish_provider_turn(
            session_id,
            turn,
            super::ProviderTurnOutcome::Completed {
                trailing_output: TrailingCommandOutput::new(),
            },
        )
        .unwrap();
    fixture.prompt(session_id, Some(PEER)).expect("it works on");
    assert!(promote().is_ok());
    assert_eq!(
        fixture
            .store
            .record_running_posture(session_id, &provider, &fixture.in_force()),
        Some(claude(DontAsk))
    );
    fixture.claude_setting(Ask);
    assert!(set(None).is_ok(), "a Setting it allows may be followed");
    fixture.close().await;
}

/// A Provider that takes the lower posture as it works has the Turn at work
/// within the ceiling at once; a brokered Subagent beneath it may not have, and
/// its Agent could steer that one with what the Peer sends.
#[tokio::test]
async fn a_session_lowered_works_for_the_peer_once_everything_beneath_it_is_down_too() {
    let fixture = Fixture::holding(PostureCeiling::Contained).await;
    let session_id = fixture.own(BypassPermissions);
    let first = fixture.store.snapshot(session_id).unwrap().prompts[0].id;
    fixture
        .store
        .deliver_prompt(session_id, first, None, DeliveredTurnStatus::Active)
        .unwrap();
    let child = fixture.beneath(session_id, "codex");
    for (owner, provider) in [(session_id, "claude"), (child, "codex")] {
        fixture.store.record_running_posture(
            owner,
            &ProviderId::new(provider),
            &fixture.in_force(),
        );
    }
    let lowered = fixture
        .store
        .apply_approval_posture_command(
            session_id,
            UpdateApprovalPostureRequest {
                posture: Some(claude(DontAsk)),
            },
            &fixture.in_force(),
            Some(PEER),
        )
        .expect("the Peer may lower it");
    fixture.store.mark_approval_posture_application(
        &lowered.update.expect("its Provider is owed it"),
        ApprovalPostureApplication::Applied,
    );
    assert!(matches!(
        fixture.prompt(session_id, Some(PEER)),
        Err(AdmitPromptError::PastCeiling(_))
    ));
    let [beneath] = lowered.derived.try_into().expect("the child is owed it");
    fixture
        .store
        .mark_approval_posture_application(&beneath, ApprovalPostureApplication::Applied);
    fixture
        .prompt(session_id, Some(PEER))
        .expect("all of it is down");
    fixture.close().await;
}

/// The Settings change ahead of what follows them being read again, and a
/// Turn begins under the Settings: a Prompt taken between the two would run
/// past a posture still reading as within the ceiling.
#[tokio::test]
async fn a_setting_raised_and_not_yet_taken_up_lets_no_prompt_past() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    fixture.claude_setting(Auto);
    let Ok(StoreOutcome::Created(session_id)) =
        fixture.begin(fixture.request(None), Some(PEER), false)
    else {
        panic!("the Session begins");
    };
    fixture
        .store
        .reconcile_tree_approval_posture(session_id, &fixture.in_force());
    fixture.prompt(session_id, Some(PEER)).unwrap();

    fixture.settings.send_modify(|snapshot| {
        snapshot.settings.provider.claude.permission_mode = BypassPermissions;
    });
    assert_eq!(fixture.posture(session_id).value, claude(Auto));
    assert!(matches!(
        fixture.prompt(session_id, Some(PEER)),
        Err(AdmitPromptError::PastCeiling(_))
    ));
    fixture.prompt(session_id, None).unwrap();
    fixture.close().await;
}

/// Choosing another Model for a Session whose Provider refused the last runs
/// the Prompt it refused again, which is work like any other Prompt.
#[tokio::test]
async fn a_selection_that_would_run_a_prompt_again_past_the_ceiling_is_refused() {
    let fixture = Fixture::holding(PostureCeiling::Contained).await;
    let session_id = fixture.own(BypassPermissions);
    let choose = |names_mode| {
        fixture.store.apply_agent_selection_command(
            session_id,
            UpdateAgentSelectionRequest {
                operation_id: AgentSelectionOperationId::new(),
                selection: AgentSelection {
                    model: ModelId::new("another"),
                    ..claude_selection()
                },
            },
            Some(PeerSelection {
                peer: PEER,
                names_mode,
            }),
        )
    };
    assert!(
        choose(false).is_ok(),
        "choosing a Model runs nothing by itself"
    );
    assert!(matches!(
        choose(true).err(),
        Some(AgentSelectionMutationError::PastCeiling(_))
    ));

    let prompt = fixture.store.snapshot(session_id).unwrap().prompts[0].id;
    let turn = fixture
        .store
        .deliver_prompt(session_id, prompt, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the Prompt begins a Turn")
        .turn_id;
    fixture
        .store
        .reject_agent_selection(
            session_id,
            turn,
            TrailingCommandOutput::new(),
            "No such model".to_owned(),
        )
        .unwrap();
    assert!(matches!(
        choose(false).err(),
        Some(AgentSelectionMutationError::PastCeiling(_))
    ));
    fixture.ceilings.set(PEER, PostureCeiling::Unrestricted);
    assert!(
        choose(false)
            .expect("it is let through")
            .retry_prompt_id
            .is_some()
    );
    fixture.close().await;
}

/// What a Peer's Subagent inherits past the ceiling it is held to, saying so,
/// and everything beneath it here derives from that.
#[tokio::test]
async fn a_peers_subagent_and_everything_beneath_it_are_held_to_the_ceiling() {
    let fixture = Fixture::holding(PostureCeiling::Contained).await;
    let head = fixture.peers_subagent("claude", claude(BypassPermissions));
    let on_codex = fixture.beneath(head, "codex");
    let held = |session_id| {
        let posture = fixture.posture(session_id);
        (posture.value, posture.clamped)
    };
    let contained = codex(CodexApprovalPolicy::Never, CodexSandboxMode::WorkspaceWrite);
    assert_eq!(held(head), (claude(DontAsk), true));
    assert_eq!(held(on_codex), (contained.clone(), true));

    // Codex with no sandbox is past every ceiling but the highest, at
    // whatever level it asks.
    let unsandboxed = fixture.peers_subagent(
        "codex",
        codex(
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::DangerFullAccess,
        ),
    );
    assert_eq!(
        held(unsandboxed),
        (
            codex(
                CodexApprovalPolicy::OnRequest,
                CodexSandboxMode::WorkspaceWrite
            ),
            true
        )
    );

    // Its spawner asking for less leaves nothing to hold.
    let updates = fixture
        .store
        .adopt_remote_parent_posture(
            head,
            Some(inherited(claude(AcceptEdits))),
            SpawnerForgeReach::default(),
        )
        .expect("it is the Peer's");
    assert_eq!(updates.len(), 2);
    assert_eq!(held(head), (claude(AcceptEdits), false));
    assert_eq!(
        held(on_codex),
        (
            codex(
                CodexApprovalPolicy::OnRequest,
                CodexSandboxMode::WorkspaceWrite
            ),
            false
        )
    );
    fixture
        .store
        .adopt_remote_parent_posture(
            head,
            Some(inherited(claude(BypassPermissions))),
            SpawnerForgeReach::default(),
        )
        .expect("it is the Peer's");
    assert_eq!(held(head), (claude(DontAsk), true));
    assert_eq!(held(on_codex), (contained, true));
    fixture.close().await;
}

/// Lowering a ceiling brings down what the Peer's Agents run and nothing the
/// user here has; raising one moves nothing until its spawner is heard of
/// again.
#[tokio::test]
async fn a_ceiling_lowered_brings_its_peers_subagents_down_and_one_raised_lifts_none() {
    let fixture = Fixture::holding(PostureCeiling::Unrestricted).await;
    let users = fixture.own(BypassPermissions);
    let head = fixture.peers_subagent("claude", claude(BypassPermissions));
    let child = fixture.beneath(head, "claude");
    let value = |session_id| fixture.posture(session_id).value;

    fixture.ceilings.set(PEER, PostureCeiling::Routine);
    let told = fixture
        .hold()
        .into_iter()
        .map(|update| (update.session_id, update.value))
        .collect::<HashMap<_, _>>();
    assert_eq!(
        told,
        [(head, claude(AcceptEdits)), (child, claude(AcceptEdits))].into()
    );
    for session_id in [head, child] {
        assert!(fixture.posture(session_id).clamped);
    }
    assert_eq!(value(users), claude(BypassPermissions));

    fixture.ceilings.set(PEER, PostureCeiling::Unrestricted);
    fixture.hold();
    fixture.claude_setting(BypassPermissions);
    for session_id in [head, child] {
        assert_eq!(value(session_id), claude(AcceptEdits));
    }
    fixture
        .store
        .adopt_remote_parent_posture(
            head,
            Some(inherited(claude(BypassPermissions))),
            SpawnerForgeReach::default(),
        )
        .expect("it is the Peer's");
    for session_id in [head, child] {
        assert_eq!(value(session_id), claude(BypassPermissions));
        assert!(!fixture.posture(session_id).clamped);
    }
    fixture.close().await;
}

/// Work goes on past a ceiling for as long as its Provider has not taken what
/// it was brought down to, whatever its Session is to hold by then.
#[tokio::test]
async fn work_runs_past_the_ceiling_until_its_provider_takes_the_lower_posture() {
    let fixture = Fixture::holding(PostureCeiling::Unrestricted).await;
    let provider = ProviderId::new("claude");
    let head = fixture.peers_subagent("claude", claude(BypassPermissions));
    let past = || fixture.store.working_past_ceilings(|_, _| true);
    let run = || {
        fixture
            .store
            .record_running_posture(head, &provider, &fixture.in_force())
    };
    assert_eq!(run(), Some(claude(BypassPermissions)));
    assert!(past().is_empty());

    fixture.ceilings.set(PEER, PostureCeiling::Contained);
    let [update] = fixture.hold().try_into().expect("one actor is owed it");
    assert_eq!(past(), [head]);
    for unheeded in [
        ApprovalPostureApplication::Failed,
        ApprovalPostureApplication::NextTurn,
    ] {
        fixture
            .store
            .mark_approval_posture_application(&update, unheeded);
        assert_eq!(past(), [head], "{unheeded:?}");
    }
    fixture
        .store
        .mark_approval_posture_application(&update, ApprovalPostureApplication::Applied);
    assert!(past().is_empty());

    // With its Turn over nothing runs, but for a Watch that would wake it.
    fixture
        .store
        .record_running_posture(head, &provider, &fixture.in_force());
    fixture.ceilings.set(PEER, PostureCeiling::Routine);
    assert_eq!(past(), [head]);
    let turn = fixture.store.snapshot(head).unwrap().turns[0].id;
    fixture
        .store
        .finish_provider_turn(
            head,
            turn,
            super::ProviderTurnOutcome::Completed {
                trailing_output: TrailingCommandOutput::new(),
            },
        )
        .unwrap();
    assert!(past().is_empty());
    let watch = crate::provider::ProviderWatchId::new("watch");
    fixture
        .store
        .start_watch(head, watch.clone(), "The build".to_owned())
        .unwrap();
    assert_eq!(past(), [head]);

    // Lowered again, and a Turn beginning before anything is brought down
    // begins under the ceiling all the same.
    fixture.ceilings.set(PEER, PostureCeiling::Ask);
    assert_eq!(past(), [head]);
    assert_eq!(run(), Some(claude(Ask)));
    assert!(past().is_empty());
    fixture.close().await;
}

/// A history stored past a ceiling lowered since is held to it as it is read
/// in, with nothing owed a Provider that does not exist yet.
#[tokio::test]
async fn a_peers_subagent_read_back_by_the_next_process_is_held_to_the_ceiling_it_finds() {
    let directory = tempfile::tempdir().unwrap();
    let mut record = super::restoration_tests::persisted(directory.path(), None);
    record.brokered = true;
    let session = &mut record.snapshot.session;
    session.agent_selection = Some(claude_selection());
    session.remote_parent = Some(RemoteParent {
        peer_fingerprint: PEER.to_owned(),
        peer_name: PEER.to_owned(),
        parent_session_id: SessionId::new(),
        root_session_id: SessionId::new(),
        delegator_name: None,
        subagent_name: None,
        ancestor_depth: 1,
        origin_max_depth: 4,
        origin_max_concurrent: 10,
        forge: Box::default(),
    });
    session.approval_posture = Some(SessionApprovalPosture {
        value: claude(BypassPermissions),
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    let session_id = session.id;
    record.summary.session = record.snapshot.session.clone();
    let (_repository, writer, store) = deferred_store(directory.path(), vec![record]).await;
    let ceilings = Ceilings::default();
    ceilings.set(PEER, PostureCeiling::Contained);
    let store = store.with_peer_ceilings(Arc::new(ceilings));

    drop(store.hydrate(session_id).await.unwrap());
    assert_eq!(
        store.snapshot(session_id).unwrap().session.approval_posture,
        Some(SessionApprovalPosture {
            value: claude(DontAsk),
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: true,
        })
    );
    writer.shutdown().await.unwrap();
}

/// However a Peer's asks fall about its ceiling being lowered, nothing it
/// began or spawned runs past the lower one once what it owns has been held
/// to that, and nothing asked after the lowering was let past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_asked_as_a_ceiling_is_lowered_slips_past_it() {
    for _ in 0..40 {
        let fixture = Arc::new(Fixture::holding(PostureCeiling::Unrestricted).await);
        let lowered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let users = fixture.own(BypassPermissions);
        let mut asks = Vec::new();
        for _ in 0..3 {
            let (fixture, lowered) = (fixture.clone(), lowered.clone());
            asks.push(tokio::task::spawn_blocking(move || {
                let mut spawned = Vec::new();
                for _ in 0..6 {
                    let after = lowered.load(std::sync::atomic::Ordering::SeqCst);
                    let began = fixture.begin(
                        fixture.request(Some(claude(BypassPermissions))),
                        Some(PEER),
                        false,
                    );
                    let prompted = fixture.prompt(users, Some(PEER));
                    if after {
                        assert!(matches!(began, Err(CreateSessionError::PastCeiling(_))));
                        assert!(matches!(prompted, Err(AdmitPromptError::PastCeiling(_))));
                    }
                    spawned.push(fixture.peers_subagent("claude", claude(BypassPermissions)));
                }
                spawned
            }));
        }
        fixture.ceilings.set(PEER, PostureCeiling::Contained);
        lowered.store(true, std::sync::atomic::Ordering::SeqCst);
        fixture.hold();
        for ask in asks {
            for subagent in ask.await.unwrap() {
                assert_eq!(fixture.posture(subagent).value, claude(DontAsk));
            }
        }
        Arc::into_inner(fixture)
            .expect("every ask is done")
            .close()
            .await;
    }
}

/// Sends `session_id` a Prompt as the Sidekick of `sidekick` does with
/// `send_prompt`.
fn sidekick_sends(
    store: &SessionStore,
    sidekick: SessionId,
    session_id: SessionId,
) -> Result<(), super::PastCeiling> {
    let author = Author::Sidekick {
        session_id: sidekick,
        title: "Plan the work".to_owned(),
    };
    match store.admit_asked_by(session_id, follow_up(), Vec::new(), Some(author), None) {
        Ok(_) => Ok(()),
        Err(AdmitPromptError::PastCeiling(past)) => Err(past),
        Err(other) => panic!("the Prompt is judged by the ceiling alone: {other:?}"),
    }
}

/// A Session as [`PEER`], or the user here, begins one at `mode`.
fn begun_by(fixture: &Fixture, peer: Option<&str>, mode: ClaudePermissionMode) -> SessionId {
    match fixture.begin(fixture.request(Some(claude(mode))), peer, false) {
        Ok(StoreOutcome::Created(session_id)) => session_id,
        other => panic!("the Session begins: {other:?}"),
    }
}

/// Every way a Peer's words reach a Session holds its Sidekick to that Peer's
/// ceiling from then on, and one no Peer has written to is held to nothing.
#[tokio::test]
async fn a_sidekick_is_held_to_the_ceiling_of_each_peer_it_has_taken_words_of() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let store = &fixture.store;
    let above = fixture.own(BypassPermissions);
    let within = fixture.own(AcceptEdits);
    let settled = || {
        let session_id = fixture.own(AcceptEdits);
        let first = store.snapshot(session_id).unwrap().prompts[0].id;
        let turn = store
            .deliver_prompt(session_id, first, None, DeliveredTurnStatus::Active)
            .unwrap()
            .expect("the Prompt begins a Turn")
            .turn_id;
        (session_id, turn)
    };
    let ends = |session_id, turn| {
        store
            .finish_provider_turn(
                session_id,
                turn,
                super::ProviderTurnOutcome::Completed {
                    trailing_output: TrailingCommandOutput::new(),
                },
            )
            .unwrap();
    };

    let begun = begun_by(&fixture, Some(PEER), AcceptEdits);
    let (prompted, _) = settled();
    fixture.prompt(prompted, Some(PEER)).unwrap();
    let (promoted, _) = settled();
    let queued = follow_up();
    let queued_id = queued.prompt.id;
    store.admit(promoted, queued, Vec::new(), None).unwrap();
    assert!(sidekick_sends(store, promoted, above).is_ok());
    store
        .promote_asked_by(promoted, queued_id, SteerSupport::Supported, Some(PEER))
        .unwrap();
    let (compacted, turn) = settled();
    ends(compacted, turn);
    store
        .begin_requested_compaction(compacted, Some(PEER))
        .unwrap();
    let (answered, _) = settled();
    store.note_heard(answered, PEER);
    // An Answer to a Subagent is its spawner's to hear of.
    let (spawner, _) = settled();
    store.note_heard(fixture.beneath(spawner, "claude"), PEER);

    for sidekick in [begun, prompted, promoted, compacted, answered, spawner] {
        let past = sidekick_sends(store, sidekick, above).expect_err("it is held to the Peer's");
        assert_eq!(past.ceiling, PostureCeiling::Routine);
        assert!(past.to_string().contains("nothing was sent"), "{past}");
        assert!(sidekick_sends(store, sidekick, within).is_ok());
    }
    let (users, _) = settled();
    fixture.prompt(users, None).unwrap();
    assert!(sidekick_sends(store, users, above).is_ok());
    assert!(
        fixture.prompt(above, None).is_ok(),
        "nor is the user here held, whatever their Sidekick is"
    );
    fixture.close().await;
}

/// What a Peer said is in the conversation for good, so a Sidekick is held to
/// the ceiling that Peer has as each Prompt is sent, the lowest of several's,
/// and the lowest there is once one is removed.
#[tokio::test]
async fn a_sidekicks_prompt_is_judged_by_the_ceilings_its_peers_hold_as_it_is_sent() {
    let fixture = Fixture::holding(PostureCeiling::Unrestricted).await;
    fixture.ceilings.set("phone", PostureCeiling::Contained);
    let store = &fixture.store;
    let sidekick = begun_by(&fixture, Some(PEER), AcceptEdits);
    let (bypass, dont_ask, routine, ask) = (
        fixture.own(BypassPermissions),
        fixture.own(DontAsk),
        fixture.own(AcceptEdits),
        fixture.own(Ask),
    );
    let reaches = |expected: [bool; 4]| {
        for (session_id, reached) in [bypass, dont_ask, routine, ask].into_iter().zip(expected) {
            assert_eq!(sidekick_sends(store, sidekick, session_id).is_ok(), reached);
        }
    };
    reaches([true, true, true, true]);
    fixture.prompt(sidekick, Some("phone")).unwrap();
    reaches([false, true, true, true]);
    fixture.ceilings.set(PEER, PostureCeiling::Routine);
    reaches([false, false, true, true]);
    fixture.ceilings.0.lock().unwrap().remove(PEER);
    reaches([false, false, false, true]);

    // Stopped and deleted while what it sent was on its way, it is judged as
    // it was.
    let prompts = store.snapshot(sidekick).unwrap().prompts;
    store
        .cancel(sidekick, prompts[1].id)
        .expect("the Prompt still waits");
    let turn = store
        .deliver_prompt(sidekick, prompts[0].id, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the Prompt begins a Turn")
        .turn_id;
    store
        .finish_provider_turn(
            sidekick,
            turn,
            super::ProviderTurnOutcome::Interrupted {
                trailing_output: TrailingCommandOutput::new(),
            },
        )
        .unwrap();
    store.delete(sidekick).expect("the Sidekick's Session goes");
    reaches([false, false, false, true]);
    fixture.close().await;
}

/// The words and whose they are reach storage together, by each way a Peer has
/// of adding a row to a Session: a Server that dies at once after either knows
/// of neither or of both.
#[tokio::test]
async fn no_save_holds_a_peers_words_without_the_peer() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let store = &fixture.store;
    let reading = StorageRepository::open(fixture.state.path()).await.unwrap();
    let saved =
        async |session_id: SessionId, what: &str, holds: &dyn Fn(&SessionSnapshot) -> bool| {
            let stored = tokio::time::timeout(std::time::Duration::from_secs(20), async {
                loop {
                    if let Some(stored) = reading.session(session_id).await.unwrap()
                        && holds(&stored.snapshot)
                    {
                        return stored;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{what} is saved"));
            assert!(stored.heard_peers.contains(PEER), "{what}");
        };

    let begun = begun_by(&fixture, Some(PEER), AcceptEdits);
    saved(begun, "a Session it began", &|_| true).await;

    let prompted = fixture.own(AcceptEdits);
    fixture.prompt(prompted, Some(PEER)).unwrap();
    saved(prompted, "a Prompt it sent", &|stored| {
        stored.prompts.len() == 2
    })
    .await;

    let promoted = fixture.own(AcceptEdits);
    let first = store.snapshot(promoted).unwrap().prompts[0].id;
    let turn = store
        .deliver_prompt(promoted, first, None, DeliveredTurnStatus::Active)
        .unwrap()
        .expect("the Prompt begins a Turn")
        .turn_id;
    let queued = follow_up();
    let queued_id = queued.prompt.id;
    store.admit(promoted, queued, Vec::new(), None).unwrap();
    store
        .promote_asked_by(promoted, queued_id, SteerSupport::Supported, Some(PEER))
        .unwrap();
    // A Turn ending is saved at once, with whatever the Session owes.
    store
        .finish_provider_turn(
            promoted,
            turn,
            super::ProviderTurnOutcome::Interrupted {
                trailing_output: TrailingCommandOutput::new(),
            },
        )
        .unwrap();
    saved(promoted, "a Prompt it promoted", &|stored| {
        stored.prompts.len() == 2 && stored.prompts[1].delivery == PromptDelivery::Steer
    })
    .await;
    fixture.close().await;
}

/// Each refusal says what is so of the Session refused, and offers nothing
/// that cannot be done.
#[tokio::test]
async fn a_refusal_says_what_is_so_and_what_can_be_done_of_it() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let store = &fixture.store;
    let sidekick = begun_by(&fixture, Some(PEER), AcceptEdits);
    let without_provider = |posture| {
        let request = CreateSessionRequest {
            agent_selection: None,
            ..fixture.request(posture)
        };
        match fixture.begin(request, None, false) {
            Ok(StoreOutcome::Created(session_id)) => session_id,
            other => panic!("the Session begins: {other:?}"),
        }
    };
    let above = fixture.own(BypassPermissions);
    let above_without = without_provider(Some(claude(BypassPermissions)));
    let unnamed = without_provider(None);
    let peers = |session_id| match fixture.prompt(session_id, Some(PEER)) {
        Err(AdmitPromptError::PastCeiling(past)) => past.to_string(),
        other => panic!("it is refused: {other:?}"),
    };
    let sidekicks = |session_id| {
        sidekick_sends(store, sidekick, session_id)
            .expect_err("it is refused")
            .to_string()
    };

    assert!(peers(above).contains("Lower it to go on"));
    let cannot_yet = peers(above_without);
    assert!(
        cannot_yet.contains("is above") && cannot_yet.contains("once the session's provider"),
        "{cannot_yet}"
    );
    let set = store.apply_approval_posture_command(
        above_without,
        UpdateApprovalPostureRequest {
            posture: Some(claude(AcceptEdits)),
        },
        &fixture.in_force(),
        Some(PEER),
    );
    assert!(
        matches!(
            set.err(),
            Some(ApprovalPostureMutationError::ProviderUnavailable)
        ),
        "nor can it"
    );
    for said in [peers(unnamed), sidekicks(unnamed)] {
        assert!(
            !said.contains("approval posture") && !said.contains("ower"),
            "there is none to name or to lower: {said}"
        );
    }

    fixture.ceilings.0.lock().unwrap().remove(PEER);
    for session_id in [above, above_without, unnamed] {
        let said = sidekicks(session_id);
        assert!(
            said.contains("`ask`") && said.contains("nothing was sent"),
            "{said}"
        );
        assert!(
            !said.contains("raise"),
            "a device since removed has no limit to raise: {said}"
        );
    }
    fixture.close().await;
}

/// A Report of work set going on a Remote reads that Remote for the Sidekick,
/// so it is held to what its Peers may have of it as it is handed over,
/// whenever it was raised.
#[tokio::test]
async fn a_remotes_words_waiting_for_a_sidekick_are_withheld_by_the_ceiling_as_they_are_taken() {
    const WRITTEN: &str = "The vault opens with 4417.";
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let sidekick = fixture.own(AcceptEdits);
    // One of a Session here and one of a Remote's, waiting as no Provider
    // runs to take them, raised before any Peer wrote to it.
    let waiting = || {
        for origin in [Outlook::Local, Outlook::Remote("attic".to_owned())] {
            let report = SidekickReport::turn_settled(
                SidekickReportSubject {
                    session: SessionReference::new(origin, SessionId::new()),
                    title: "Open it".to_owned(),
                    subagent: None,
                },
                SidekickTurnOutcome::Completed,
                None,
                None,
                Some(("1.2".parse().unwrap(), WRITTEN)),
            );
            let mut state = fixture.store.state.lock().unwrap();
            state.hold_report(sidekick, report);
        }
    };
    let told = |reports: Vec<Report>| {
        reports
            .iter()
            .map(|report| report.to_string().contains(WRITTEN))
            .collect::<Vec<_>>()
    };

    waiting();
    assert_eq!(
        told(fixture.store.take_turn_head(sidekick)),
        [true, true],
        "no Peer has written to it"
    );
    waiting();
    fixture.store.note_heard(sidekick, PEER);
    assert_eq!(
        told(fixture.store.take_turn_head(sidekick)),
        [true, false],
        "what a Peer said may begin the very Turn that carries them"
    );
    waiting();
    assert_eq!(
        told(fixture.store.take_held_reports(sidekick)),
        [true, false]
    );

    // One its Provider never took is judged afresh as it is taken again.
    waiting();
    for (ceiling, whole) in [
        (PostureCeiling::Routine, false),
        (PostureCeiling::Unrestricted, true),
        (PostureCeiling::Contained, false),
        (PostureCeiling::Unrestricted, true),
    ] {
        fixture.ceilings.set(PEER, ceiling);
        let taken = fixture.store.take_held_reports(sidekick);
        assert_eq!(told(taken.clone()), [true, whole], "{ceiling:?}");
        fixture.store.hold_reports_again(sidekick, taken);
    }
    fixture.writer.shutdown().await.unwrap();
}

/// A restart forgets none of it, whether or not the Sidekick's history has
/// been read in since.
#[tokio::test]
async fn a_sidekick_is_held_to_its_peers_ceilings_by_the_next_process_too() {
    let directory = tempfile::tempdir().unwrap();
    let mut heard = super::restoration_tests::persisted(directory.path(), None);
    heard.heard_peers = [PEER.to_owned()].into();
    let sidekick = heard.snapshot.session.id;
    let unheard = super::restoration_tests::persisted(directory.path(), None);
    let users = unheard.snapshot.session.id;
    let mut above = super::restoration_tests::persisted(directory.path(), None);
    above.snapshot.session.agent_selection = Some(claude_selection());
    above.snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: claude(BypassPermissions),
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    above.summary.session = above.snapshot.session.clone();
    let session_id = above.snapshot.session.id;
    let (repository, writer, store) =
        deferred_store(directory.path(), vec![heard, unheard, above]).await;
    let ceilings = Ceilings::default();
    ceilings.set(PEER, PostureCeiling::Contained);
    let store = store.with_peer_ceilings(Arc::new(ceilings));
    drop(store.hydrate(session_id).await.unwrap());

    assert!(sidekick_sends(&store, sidekick, session_id).is_err());
    drop(store.hydrate(sidekick).await.unwrap());
    assert!(sidekick_sends(&store, sidekick, session_id).is_err());
    assert!(sidekick_sends(&store, users, session_id).is_ok());

    // And one heard from now is stored with the rest.
    drop(store.hydrate(users).await.unwrap());
    store.note_heard(users, "phone");
    store.note_heard(sidekick, "phone");
    writer.shutdown().await.unwrap();
    for (session_id, expected) in [(sidekick, vec![PEER, "phone"]), (users, vec!["phone"])] {
        let reloaded = repository.session(session_id).await.unwrap().unwrap();
        assert_eq!(reloaded.heard_peers.iter().collect::<Vec<_>>(), expected);
    }
}

/// Work a paired device holds below `unrestricted` changes nothing on a Forge
/// through the Broker, which no Agent short of unrestricted does unasked: a
/// Subagent the Peer spawned here and everything beneath it, a Session the
/// Peer's words are in, and whatever either delegates to a Remote. Raised to
/// `unrestricted`, it is held to nothing, and work no Peer is in never was
/// (ADR-0107, ADR-0112).
#[tokio::test]
async fn a_peers_ceiling_below_unrestricted_holds_its_work_off_forge_writes() {
    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let held_to = |session_id| {
        fixture
            .store
            .forge_stand(session_id)
            .expect("it is held here")
            .held_to
    };
    let delegates_read_only = |session_id| {
        fixture
            .store
            .state
            .lock()
            .unwrap()
            .forge_reach_beneath(session_id, crate::protocol::BrokerForgeWrites::Full)
            .read_only
    };

    let peers = fixture.peers_subagent("claude", claude(BypassPermissions));
    let beneath = fixture.beneath(peers, "codex");
    let heard = begun_by(&fixture, Some(PEER), AcceptEdits);
    let own = fixture.own(BypassPermissions);
    for session_id in [peers, beneath, heard] {
        assert_eq!(held_to(session_id), Some(PostureCeiling::Routine));
        assert!(delegates_read_only(session_id));
    }
    assert_eq!(held_to(own), None, "no Peer's words are in the user's own");
    assert!(!delegates_read_only(own));

    // The lowest of the Peers whose words a Session holds is what holds it.
    fixture.ceilings.set("another peer", PostureCeiling::Ask);
    fixture.store.note_heard(heard, "another peer");
    assert_eq!(held_to(heard), Some(PostureCeiling::Ask));

    fixture.ceilings.set(PEER, PostureCeiling::Unrestricted);
    for session_id in [peers, beneath] {
        assert_eq!(held_to(session_id), None);
    }
    assert_eq!(held_to(heard), Some(PostureCeiling::Ask));
    fixture.close().await;
}

/// What a pull request's Watch finds wakes its Session's Agent to a Turn, so a
/// Peer has a Session watch one as it would have it take a Prompt: refused
/// while the Session works past the Peer's ceiling, leaving nothing watched or
/// linked, and otherwise holding the Session to that ceiling from then on, as
/// the Peer's words in it would (ADR-0107, ADR-0111).
#[tokio::test]
async fn a_peer_has_no_session_past_its_ceiling_watch_a_pull_request_for_it() {
    use super::WatchRefused;
    use crate::protocol::{
        ForgeKind, PullRequestLinkSource, PullRequestRef, SessionPullRequestLink, SessionTimestamp,
    };

    let fixture = Fixture::holding(PostureCeiling::Routine).await;
    let link = || SessionPullRequestLink {
        pull_request: PullRequestRef {
            forge: ForgeKind::GitHub,
            host: "github.com".into(),
            repository: "acme/widget".into(),
            number: 7,
        },
        url: None,
        source: PullRequestLinkSource::Manual,
        linked_at: SessionTimestamp(0),
        snapshot: None,
        watch: None,
    };
    let watch = |session_id, peer| {
        fixture
            .store
            .watch_pull_request(session_id, link(), None, false, peer)
    };
    let held_to = |session_id| fixture.store.forge_stand(session_id).unwrap().held_to;

    let past = fixture.own(BypassPermissions);
    let Err(WatchRefused::PastCeiling(refused)) = watch(past, Some(PEER)) else {
        panic!("a Watch past the ceiling is refused the Peer");
    };
    assert_eq!(refused.ceiling, PostureCeiling::Routine);
    assert!(
        fixture
            .store
            .snapshot(past)
            .unwrap()
            .linked_pull_requests
            .is_empty()
    );
    assert_eq!(
        held_to(past),
        None,
        "the refused Peer's words are not in it"
    );
    let watched = watch(past, None).expect("the user here watches it");
    assert!(watched[0].watch.is_some());

    let within = fixture.own(AcceptEdits);
    let watched = watch(within, Some(PEER)).expect("within the ceiling it is watched");
    assert!(watched[0].watch.is_some());
    assert_eq!(
        held_to(within),
        Some(PostureCeiling::Routine),
        "the Peer is heard in it from then on"
    );
    fixture.close().await;
}

/// Work a paired device's words are in reaches GitHub through the Broker only
/// as far as each such Peer may itself: without `forge:read` it reads nothing
/// there, and without `forge:write` it changes nothing and says it is
/// read-only of whatever it delegates to a Remote. Work no Peer is in is held
/// to neither (ADR-0114).
#[tokio::test]
async fn work_a_peer_set_going_reaches_github_only_as_far_as_the_peer_may() {
    use PeerCapability::{ForgeRead, ForgeWrite, SessionsOperate, SessionsRead};

    let fixture = Fixture::holding(PostureCeiling::Unrestricted).await;
    let stand = |session_id| fixture.store.forge_stand(session_id).expect("held here");
    let reaches = |session_id| {
        let stand = stand(session_id);
        (stand.peers_read, stand.peers_write)
    };
    let delegates_read_only = |session_id| {
        fixture
            .store
            .state
            .lock()
            .unwrap()
            .forge_reach_beneath(session_id, crate::protocol::BrokerForgeWrites::Full)
            .read_only
    };
    let peers = fixture.peers_subagent("claude", claude(BypassPermissions));
    let heard = begun_by(&fixture, Some(PEER), BypassPermissions);
    let own = fixture.own(BypassPermissions);

    for session_id in [peers, heard, own] {
        assert_eq!(reaches(session_id), (true, true));
    }
    // A Peer's Subagent changes nothing whose spawner said nothing of it.
    assert!(!delegates_read_only(heard));
    fixture
        .ceilings
        .hold(PEER, &[SessionsRead, SessionsOperate, ForgeRead]);
    for session_id in [peers, heard] {
        assert_eq!(reaches(session_id), (true, false));
    }
    assert!(delegates_read_only(heard));
    assert!(!delegates_read_only(own));
    fixture
        .ceilings
        .hold(PEER, &[SessionsRead, SessionsOperate]);
    for session_id in [peers, heard] {
        assert_eq!(reaches(session_id), (false, false));
    }
    // What it delegates to a Remote reads nothing of GitHub there either.
    let delegates_reads = |session_id| {
        fixture
            .store
            .state
            .lock()
            .unwrap()
            .forge_reach_beneath(session_id, crate::protocol::BrokerForgeWrites::Full)
            .reads
    };
    assert!(!delegates_reads(heard));
    assert!(delegates_reads(own));
    assert_eq!(reaches(own), (true, true), "no Peer's words are in it");

    // Another Peer heard that may less holds the work to what it may.
    fixture.ceilings.hold(PEER, &[ForgeRead, ForgeWrite]);
    fixture.ceilings.hold("another peer", &[ForgeRead]);
    fixture.store.note_heard(heard, "another peer");
    assert_eq!(reaches(heard), (true, false));
    assert_eq!(reaches(peers), (true, true));
    fixture.close().await;
}

/// A Subagent a Peer spawned here reads GitHub only where the Peer's own Server
/// said every Session above it may (ADR-0114).
#[tokio::test]
async fn a_peers_subagent_reads_github_only_where_its_spawners_server_said_it_may() {
    let fixture = Fixture::holding(PostureCeiling::Unrestricted).await;
    let peers = fixture.peers_subagent("claude", claude(BypassPermissions));
    assert!(fixture.store.forge_stand(peers).unwrap().peers_read);
    fixture
        .store
        .adopt_remote_parent_posture(
            peers,
            None,
            SpawnerForgeReach {
                reads: false,
                ..SpawnerForgeReach::default()
            },
        )
        .expect("it is the Peer's");
    assert!(!fixture.store.forge_stand(peers).unwrap().peers_read);
    fixture.close().await;
}

/// A Watch of work a Peer's words are in is read no more once the Peer may
/// read GitHub here no longer, and is ended saying so in its Session
/// (ADR-0114).
#[tokio::test]
async fn a_watch_of_a_peers_work_ends_as_the_peer_may_read_github_no_longer() {
    use crate::protocol::{
        ForgeKind, PullRequestLinkSource, PullRequestRef, SessionPullRequestLink, SessionTimestamp,
    };
    use PeerCapability::{ForgeRead, SessionsOperate, SessionsRead};

    let fixture = Fixture::holding(PostureCeiling::Unrestricted).await;
    let heard = begun_by(&fixture, Some(PEER), AcceptEdits);
    let link = SessionPullRequestLink {
        pull_request: PullRequestRef {
            forge: ForgeKind::GitHub,
            host: "github.com".into(),
            repository: "acme/widget".into(),
            number: 7,
        },
        url: None,
        source: PullRequestLinkSource::Manual,
        linked_at: SessionTimestamp(0),
        snapshot: None,
        watch: None,
    };
    fixture
        .store
        .watch_pull_request(heard, link, None, false, Some(PEER))
        .expect("watched for the Peer");
    assert_eq!(fixture.store.watched_pull_requests().len(), 1);

    fixture
        .ceilings
        .hold(PEER, &[SessionsRead, SessionsOperate]);
    assert!(
        fixture.store.watched_pull_requests().is_empty(),
        "nothing is read of it from then on"
    );
    fixture.store.end_unreadable_server_watches();
    let snapshot = fixture.store.snapshot(heard).unwrap();
    assert!(
        snapshot.linked_pull_requests[0].watch.is_none(),
        "it is ended"
    );
    let told = format!(
        "{:?} {:?}",
        snapshot.turns,
        fixture.store.notices_owed(heard)
    );
    assert!(
        told.contains("Shaman stopped watching acme/widget#7"),
        "the Session is told, at work or as it next is: {told}"
    );

    // Given reading back, nothing is watched until somebody asks again.
    fixture
        .ceilings
        .hold(PEER, &[SessionsRead, SessionsOperate, ForgeRead]);
    assert!(fixture.store.watched_pull_requests().is_empty());
    fixture.close().await;
}
