//! A Remote that lets this side do less than everything: what each surface
//! says of it, what is offered no more, and what comes back by itself as the
//! Remote allows it again.

use std::path::Path;

use crate::tui_rendering::support::{
    SIZES, add_activity, application_looking_at_studio, approval_activity, assert_says,
    assert_says_nothing_of, begins_with, buffer_rows, deliver_remotes, deliver_settings, invoke,
    key, landing_is_resolved, last_chosen, left_click_at, model_descriptor, named_workspace_path,
    navigable_session_snapshot, nothing_is_there, remote_granting, rendered_application_buffer,
    rendered_application_rows_at, said, text_position, type_terminal_text, workspace_listing,
};
use crossterm::event::{KeyCode, KeyModifiers};
use shaman::{
    managed_client::{ManagedEvent, SessionEvent},
    protocol::{
        Activity, AgentSelection, ApprovalOutcome, ApprovalPosture, ApprovalPostureApplication,
        ApprovalSubject, ClaudePermissionMode, CodexApprovalPolicy, CodexSandboxMode,
        EffectiveSettings, ModelAvailability, ModelCatalog, ModelId, ModelOptionChoice,
        ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId, ModelOptionKind,
        ModelOptionRole, Origin, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling,
        Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus, ProviderCatalogStatus,
        ProviderId, ProviderModelCatalog, RemoteHealth, RemoteStatus, Repository, RepositoryId,
        RepositoryLocation, SessionApprovalPosture, SessionErrorCode, SessionId, SessionReference,
        SessionSnapshot, SessionStatus, SessionTimestamp, SourceControlAvailability,
        SourceControlCapabilities, TurnId, TurnStatus, UpdateApprovalPostureRequest, Workspace,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId,
        WorkspaceResolutionSurface,
    },
};

fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

fn without(capability: PeerCapability) -> PeerGrant {
    PeerGrant::new(
        PeerCapability::ALL
            .into_iter()
            .filter(|held| *held != capability),
        PostureCeiling::Unrestricted,
    )
}

fn limited_to(ceiling: PostureCeiling) -> PeerGrant {
    PeerGrant::new(PeerCapability::ALL, ceiling)
}

/// An Application on `studio`'s Landing, which lets this side do what `grant`
/// says; none of one older than Grants.
fn looking_at(grant: Option<PeerGrant>) -> Application {
    let mut application = application_looking_at_studio();
    deliver_remotes(&mut application, vec![remote_granting("studio", grant)]);
    application
}

fn grants(application: &mut Application, grant: PeerGrant) {
    deliver_remotes(application, vec![remote_granting("studio", Some(grant))]);
}

/// A Session of `studio`'s running under `posture`, open in `application`.
fn open_session(application: &mut Application, posture: ApprovalPosture) -> SessionSnapshot {
    let mut snapshot = navigable_session_snapshot(SessionId::new(), Path::new("."), 1);
    let provider = match posture {
        ApprovalPosture::Codex { .. } => "codex",
        _ => "claude",
    };
    snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new("test-model"),
        options: Vec::new(),
    });
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: posture,
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot.clone()))
        .expect("open the session");
    snapshot
}

const fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

const ROUTINE: ApprovalPosture = claude(ClaudePermissionMode::AcceptEdits);

const READ_ONLY: &str = "Read-only access on studio — ask its owner to allow operating sessions";

/// `/connect` says beside each Remote what it lets this side do, and nothing of
/// one older than Grants.
#[test]
fn connect_says_what_each_remote_lets_this_side_do() {
    let mut application = application_looking_at_studio();
    let remotes = vec![
        remote_granting("attic", Some(PeerGrant::new([], PostureCeiling::Routine))),
        remote_granting("desk", Some(PeerGrantPreset::Operate.grant())),
        remote_granting("old", None),
        remote_granting("studio", Some(PeerGrantPreset::Full.grant())),
        remote_granting("tower", Some(limited_to(PostureCeiling::Unknown))),
    ];
    deliver_remotes(&mut application, remotes.clone());
    type_terminal_text(&mut application, "/connect");
    key(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(remotes.clone()))
        .expect("list the remotes");
    let row = |application: &Application, name: &str| {
        rendered_application_rows_at(application, 120, 30)
            .into_iter()
            .find(|row| {
                row.contains(&format!("{name}  ")) || row.contains(&format!("{name} [current]"))
            })
            .unwrap_or_else(|| panic!("{name} is listed"))
    };
    assert!(row(&application, "attic").contains("Available · Paused"));
    assert!(row(&application, "desk").contains("· Operate · routine"));
    assert!(
        row(&application, "old")
            .trim_matches(|character: char| character == '│' || character.is_whitespace())
            .ends_with("Available"),
        "nothing is said of one that says nothing"
    );
    assert!(row(&application, "studio").contains("· Full"));
    assert!(row(&application, "tower").contains("· Full · unknown limit"));

    // It follows what they come to allow.
    let mut remotes = remotes;
    remotes[0] = remote_granting("attic", Some(PeerGrantPreset::Observe.grant()));
    deliver_remotes(&mut application, remotes);
    assert!(row(&application, "attic").contains("· Observe · ask"));
}

/// Nothing is said on the surfaces this side works in where nothing is limited.
#[test]
fn a_remote_that_limits_nothing_is_worked_with_as_ever() {
    for grant in [None, Some(PeerGrantPreset::Full.grant())] {
        let mut application = looking_at(grant);
        let landing = said(&application, (140, 40));
        assert!(landing.contains("On studio · "), "{landing}");
        assert!(landing.contains("Type a prompt"), "{landing}");
        open_session(
            &mut application,
            claude(ClaudePermissionMode::BypassPermissions),
        );
        for unwanted in ["[", "limit", "Read-only", "Lower this session"] {
            assert_says_nothing_of(&application, unwanted);
        }
    }
}

#[test]
fn the_landing_and_the_header_wear_one_quiet_tag_of_what_is_limited() {
    for (grant, tag) in [
        (PeerGrant::new([], PostureCeiling::Ask), "[paused]"),
        (
            without(PeerCapability::SessionsRead),
            "[sessions not allowed]",
        ),
        (without(PeerCapability::SessionsOperate), "[read-only]"),
        (limited_to(PostureCeiling::Routine), "[routine limit]"),
        (limited_to(PostureCeiling::Unknown), "[unknown limit]"),
    ] {
        let mut application = looking_at(Some(grant));
        assert!(
            said(&application, (140, 40)).contains(&format!("studio {tag}")),
            "{tag} on the landing"
        );
        open_session(&mut application, ROUTINE);
        let header = rendered_application_rows_at(&application, 140, 40).remove(0);
        assert!(header.contains(&format!("studio {tag}")), "{header}");
    }
}

#[test]
fn a_session_that_may_only_be_read_says_so_where_its_composer_was_keeping_the_draft() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    open_session(&mut application, ROUTINE);
    type_terminal_text(&mut application, "words worth keeping");

    grants(&mut application, PeerGrantPreset::Observe.grant());
    assert_says(&application, READ_ONLY);
    assert_says_nothing_of(&application, "words worth keeping");
    assert_says_nothing_of(&application, "Type a prompt");

    application
        .handle_terminal_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        ))
        .unwrap();
    assert_eq!(
        key(&mut application, KeyCode::Char('s')),
        ApplicationTransition::BeginConnecting
    );
    key(&mut application, KeyCode::Esc);
    assert_says(&application, READ_ONLY);

    // Nothing typed there goes anywhere.
    type_terminal_text(&mut application, "more");
    for code in [KeyCode::Enter, KeyCode::Up, KeyCode::Tab] {
        assert_eq!(key(&mut application, code), ApplicationTransition::Continue);
    }
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("ask to send"),
        ApplicationTransition::Continue
    );
    assert_says(&application, READ_ONLY);

    grants(&mut application, PeerGrantPreset::Full.grant());
    assert_says(&application, "words worth keeping");
    assert_says_nothing_of(&application, "words worth keepingmore");
    assert!(matches!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
            .expect("send it"),
        ApplicationTransition::AdmitPrompt { .. }
    ));
}

/// A command is still run from there, or a reader on a Remote that allows
/// nothing could not leave it, and the draft is none the wiser.
#[test]
fn a_command_is_run_where_a_session_may_only_be_read() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    type_terminal_text(&mut application, "words worth keeping");
    grants(&mut application, PeerGrant::new([], PostureCeiling::Ask));
    assert_says(
        &application,
        "Access to studio is paused. Its owner can resume it there.",
    );

    type_terminal_text(&mut application, "/connect");
    assert_says(&application, "/connect");
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginConnecting
    );
    key(&mut application, KeyCode::Esc);

    // What is no command is refused, and stays to be corrected.
    type_terminal_text(&mut application, "/ hello");
    key(&mut application, KeyCode::Enter);
    assert!(
        said(&application, (90, 24))
            .contains("Access to studio is paused. Its owner can resume it there.")
    );
    assert_says(&application, "/ hello");

    grants(&mut application, PeerGrantPreset::Full.grant());
    assert_says(&application, "words worth keeping");
    assert_says_nothing_of(&application, "hello");
}

#[test]
fn what_changes_sessions_is_refused_saying_why_where_they_may_only_be_read() {
    for command in [
        SemanticCommandId::SessionSidekick,
        SemanticCommandId::SessionSettle,
        SemanticCommandId::SessionRename,
        SemanticCommandId::SessionMove,
        SemanticCommandId::SessionDelete,
        SemanticCommandId::SessionCompact,
        SemanticCommandId::QueuedPromptsOpen,
        SemanticCommandId::WorktreeList,
        SemanticCommandId::ModelList,
        SemanticCommandId::ModelOptions,
        SemanticCommandId::ApprovalPostureOpen,
        SemanticCommandId::ApprovalPostureCycle,
    ] {
        let mut application = looking_at(Some(PeerGrantPreset::Observe.grant()));
        open_session(&mut application, ROUTINE);
        assert_eq!(
            invoke(&mut application, command),
            ApplicationTransition::Continue,
            "{command:?}"
        );
        let said = said(&application, (200, 40));
        assert!(
            said.contains(&format!("Error: {READ_ONLY}")),
            "{command:?}: {said}"
        );
    }
}

/// What waits in a queue is shown as its Remote narrows what it allows, with
/// nothing offered of it and nothing asked.
#[test]
fn nothing_is_asked_of_a_queued_prompt_where_sessions_may_only_be_read() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    let mut snapshot = open_session(&mut application, ROUTINE);
    snapshot.revision.0 += 1;
    snapshot.prompts.push(Prompt {
        id: PromptId::new(),
        text: "wait your turn".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(snapshot.prompts.len() as u64 + 1),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
        .expect("the prompt waits");
    invoke(&mut application, SemanticCommandId::QueuedPromptsOpen);
    assert_says(&application, " cancel ");

    grants(&mut application, PeerGrantPreset::Observe.grant());
    assert_says(&application, "wait your turn");
    for offered in ["Pending ·", " cancel "] {
        assert_says_nothing_of(&application, offered);
    }
    for command in [
        CommandId::PromoteSelectedPrompt,
        CommandId::CancelSelectedPrompt,
    ] {
        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(command))
                .expect("ask it of the queued prompt"),
            ApplicationTransition::Continue
        );
        assert_says(&application, READ_ONLY);
    }

    // Past the limit it is still taken back, and not steered with.
    grants(&mut application, limited_to(PostureCeiling::Ask));
    invoke(&mut application, SemanticCommandId::QueuedPromptsOpen);
    assert_says(&application, " cancel ");
    assert_says_nothing_of(&application, " steer ");
    assert!(matches!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::CancelSelectedPrompt))
            .expect("take it back"),
        ApplicationTransition::CancelPrompt { .. }
    ));
}

/// An Approval of the open Session, waiting.
fn awaiting_an_approval(application: &mut Application) -> SessionSnapshot {
    let mut snapshot = open_session(application, ROUTINE);
    let turn_id: TurnId = snapshot.turns[0].id;
    snapshot.turns[0].status = TurnStatus::Active;
    let activity = approval_activity(
        turn_id,
        ApprovalSubject::Network {
            host_or_url: "https://api.example.test/v1".into(),
        },
        Some("Download build metadata"),
        ApprovalOutcome::Pending,
        None,
    );
    let Activity::Approval { approval, .. } = &activity else {
        unreachable!("built as an approval")
    };
    snapshot.pending_approvals = vec![approval.id];
    snapshot.pending_approvals_revision = snapshot.revision;
    add_activity(&mut snapshot, activity);
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            snapshot.clone(),
        )))
        .expect("hear the approval");
    snapshot
}

#[test]
fn an_approval_is_shown_and_neither_presents_itself_nor_is_answered_where_sessions_are_only_read() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()))
        .with_intervention_arming_delay(std::time::Duration::ZERO);
    awaiting_an_approval(&mut application);
    assert_says(&application, "Accept");

    // Narrowed as it stands, its panel goes, and nothing says how to answer.
    grants(&mut application, PeerGrantPreset::Observe.grant());
    for size in SIZES {
        let said = said(&application, size);
        assert!(said.contains("Approval pending (1) · read-only"), "{said}");
        assert!(!said.contains("Ctrl+Y"), "{said}");
        assert!(!said.contains("Decline"), "{said}");
    }
    let wide = said(&application, (140, 40));
    assert!(wide.contains("Approval · "), "in the transcript: {wide}");
    for command in [
        SemanticCommandId::ApprovalOpen,
        SemanticCommandId::ApprovalAccept,
        SemanticCommandId::ApprovalDecline,
    ] {
        assert_eq!(
            invoke(&mut application, command),
            ApplicationTransition::Continue
        );
    }
    assert_says_nothing_of(&application, "Decline");

    grants(&mut application, PeerGrantPreset::Operate.grant());
    assert_says(&application, "Accept");
    let transition = invoke(&mut application, SemanticCommandId::ApprovalAccept);
    assert!(
        matches!(transition, ApplicationTransition::SubmitDecision { .. }),
        "{transition:?}"
    );
}

const NO_BROWSING: &str = "Directory browsing is not allowed on studio";

#[test]
fn directories_are_not_browsed_where_that_is_not_allowed_and_workspaces_are_still_chosen() {
    let mut application = looking_at(Some(without(PeerCapability::FilesystemRead)));
    assert_eq!(
        invoke(&mut application, SemanticCommandId::WorkspaceBrowse),
        ApplicationTransition::Continue
    );
    assert!(said(&application, (140, 40)).contains(NO_BROWSING));

    // The Workspace Picker opens, and says the same of its Browse row.
    let ApplicationTransition::ListWorkspaces(request) =
        invoke(&mut application, SemanticCommandId::WorkspaceList)
    else {
        panic!("the workspaces are listed");
    };
    let path = named_workspace_path("shaman");
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: workspace_listing(vec![Workspace::directory(path.clone())]),
        })
        .expect("list the workspaces");
    assert_eq!(
        invoke(&mut application, SemanticCommandId::WorkspaceBrowse),
        ApplicationTransition::Continue
    );
    let picker = said(&application, (140, 40));
    assert!(
        picker.contains("shaman") && picker.contains(NO_BROWSING),
        "{picker}"
    );

    // One listed is worked in as listed, its Server asked to read nothing.
    key(&mut application, KeyCode::Esc);
    let ApplicationTransition::ListWorkspaces(request) =
        invoke(&mut application, SemanticCommandId::WorkspaceList)
    else {
        panic!("the workspaces are listed");
    };
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: workspace_listing(vec![Workspace::directory(path.clone())]),
        })
        .expect("list the workspaces");
    type_terminal_text(&mut application, "shaman");
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::DetachSession
    );
    let landing = said(&application, (140, 40));
    assert!(landing.contains("shaman"), "{landing}");
    assert!(!landing.contains("· unavailable"), "{landing}");
}

/// What was being written of a Workspace stays as its Remote narrows what it
/// allows, saying why it cannot be saved where its reader is looking.
#[test]
fn a_description_being_written_says_why_it_cannot_be_saved() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    let ApplicationTransition::ListWorkspaces(request) =
        invoke(&mut application, SemanticCommandId::WorkspaceList)
    else {
        panic!("the workspaces are listed");
    };
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: workspace_listing(vec![Workspace::directory(named_workspace_path("shaman"))]),
        })
        .expect("list the workspaces");
    type_terminal_text(&mut application, "shaman");
    invoke(
        &mut application,
        SemanticCommandId::WorkspaceDescriptionEdit,
    );
    type_terminal_text(&mut application, "Mine");

    grants(&mut application, PeerGrantPreset::Observe.grant());
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let editor = said(&application, (140, 40));
    assert!(
        editor.contains("Describe shaman › Mine Read-only access on studio"),
        "{editor}"
    );

    grants(&mut application, PeerGrantPreset::Full.grant());
    assert!(matches!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::SetWorkspaceDescription { description, .. } if description == "Mine"
    ));
}

#[test]
fn moving_the_landing_to_a_remote_whose_directories_are_not_read_asks_for_none() {
    let mut application = Application::default();
    crate::support::drawn::access_snapshot(&mut application);
    deliver_remotes(
        &mut application,
        vec![remote_granting(
            "studio",
            Some(without(PeerCapability::FilesystemRead)),
        )],
    );
    type_terminal_text(&mut application, "/connect");
    key(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![remote_granting(
            "studio",
            Some(without(PeerCapability::FilesystemRead)),
        )]))
        .expect("list the remotes");
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                status: RemoteStatus::Available,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .expect("probe the remote");
    // Chosen while it let its directories be read, and listed no longer.
    last_chosen(
        &mut application,
        &[(
            studio(),
            &Workspace::directory(named_workspace_path("atlas")),
        )],
    );
    key(&mut application, KeyCode::Down);
    key(&mut application, KeyCode::Enter);
    nothing_is_there(&mut application);
    let landing = said(&application, (140, 40));
    assert!(
        landing.contains("On studio · Choose a workspace to start a session"),
        "{landing}"
    );

    type_terminal_text(&mut application, "begin something");
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let landing = said(&application, (140, 40));
    assert!(
        landing.starts_with("Choose a workspace to start a session"),
        "said over the draft: {landing}"
    );
    assert!(landing.contains("begin something"), "{landing}");

    // Allowed, where to work there is asked for by itself.
    grants(&mut application, PeerGrantPreset::Full.grant());
    let asked = application.take_asked_again();
    assert!(
        asked.iter().any(|asked| matches!(
            asked,
            ApplicationTransition::ResolveWorkspace { origin, .. } if *origin == studio()
        )),
        "{asked:?}"
    );
}

/// Asked where to work before its grant was heard to stop, the Remote refuses,
/// which is the reader's to hear nothing of: it is asked again once it may be.
#[test]
fn a_landing_refused_as_it_was_being_resolved_is_resolved_once_that_is_allowed_again() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    let atlas = Workspace::directory(named_workspace_path("atlas"));
    last_chosen(&mut application, &[(studio(), &atlas)]);
    let asks_where = |application: &mut Application| {
        application
            .take_asked_again()
            .into_iter()
            .find_map(|asked| match asked {
                ApplicationTransition::ResolveWorkspace {
                    origin, request_id, ..
                } if origin == studio() => Some(request_id),
                _ => None,
            })
    };
    let request_id = asks_where(&mut application).expect("it is asked");
    grants(&mut application, without(PeerCapability::FilesystemRead));
    application
        .handle_event(ApplicationEvent::WorkspaceResolved {
            origin: studio(),
            surface: WorkspaceResolutionSurface::Landing,
            request_id,
            result: Err(NO_BROWSING.to_owned()),
        })
        .expect("hear it is refused");
    assert_eq!(asks_where(&mut application), None);
    let landing = said(&application, (140, 40));
    assert!(landing.contains("On studio"), "{landing}");
    assert!(!landing.contains(NO_BROWSING), "{landing}");

    grants(&mut application, PeerGrantPreset::Full.grant());
    assert!(asks_where(&mut application).is_some());
}

/// A bare repository's own path is no directory to work in.
#[test]
fn a_bare_repository_listed_asks_for_a_working_copy_rather_than_standing_in_it() {
    let mut application = looking_at(Some(without(PeerCapability::FilesystemRead)));
    let path = named_workspace_path("bare");
    let mut workspace = Workspace::directory(path.clone());
    workspace.repository = Some(Box::new(Repository {
        id: RepositoryId("bare".to_owned()),
        system: "git".to_owned(),
        metadata_directory: path.clone(),
        location: RepositoryLocation::Bare { root: path },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
        origin_url: None,
    }));
    let ApplicationTransition::ListWorkspaces(request) =
        invoke(&mut application, SemanticCommandId::WorkspaceList)
    else {
        panic!("the workspaces are listed");
    };
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: workspace_listing(vec![workspace]),
        })
        .expect("list the workspaces");
    type_terminal_text(&mut application, "bare");
    key(&mut application, KeyCode::Enter);
    let landing = said(&application, (140, 40));
    assert!(
        landing.contains("bare · Choose a working copy to start a session"),
        "{landing}"
    );
}

const NO_USAGE: &str = "Usage metrics are not allowed on studio";

/// The Usage Metrics view needs a larger terminal than the rest.
#[track_caller]
fn assert_says_where_figures_fit(application: &Application, wanted: &str) {
    for size in [(140, 40), (90, 24)] {
        let said = said(application, size);
        assert!(said.contains(wanted), "{wanted:?} at {size:?}: {said}");
    }
}

#[test]
fn usage_metrics_say_they_are_not_allowed_on_the_machine_chosen_or_read_already() {
    let mut application = looking_at(Some(without(PeerCapability::UsageRead)));
    assert!(matches!(
        invoke(&mut application, SemanticCommandId::MetricsShow),
        ApplicationTransition::ReadUsageMetrics {
            origin: Origin::Local,
            ..
        }
    ));
    assert_eq!(
        invoke(&mut application, SemanticCommandId::MetricsMachineNext),
        ApplicationTransition::Continue,
        "nothing is asked of the remote"
    );
    assert_says_where_figures_fit(&application, NO_USAGE);

    grants(&mut application, PeerGrantPreset::Full.grant());
    let asked = application.take_asked_again();
    assert!(
        asked
            .iter()
            .any(|asked| matches!(asked, ApplicationTransition::ReadUsageMetrics { .. })),
        "allowed, they are read by themselves: {asked:?}"
    );
    grants(&mut application, without(PeerCapability::UsageRead));
    assert_says_where_figures_fit(&application, NO_USAGE);
}

/// The catalog `studio` lists, whose Settings give Claude `posture`, and whose
/// ACP Provider has a mode to choose.
fn studio_lists(application: &mut Application, posture: ApprovalPosture) {
    let mut agent = model_descriptor(
        "agent",
        "agent-model",
        "Agent model",
        false,
        ModelAvailability::Available,
    );
    agent.options = vec![ModelOptionDescriptor {
        id: ModelOptionId::new("mode"),
        label: "Mode".to_owned(),
        description: None,
        role: ModelOptionRole::Mode,
        kind: ModelOptionKind::Select {
            choices: ["plan", "code"]
                .map(|id| ModelOptionChoice {
                    id: ModelOptionChoiceId::new(id),
                    label: id.to_owned(),
                    description: None,
                    availability: ModelAvailability::Available,
                })
                .to_vec(),
            default: ModelOptionChoiceId::new("plan"),
        },
    }];
    let provider = |id: &str, models, approval_posture| ProviderModelCatalog {
        provider: ProviderId::new(id),
        display_name: id.to_owned(),
        models,
        status: ProviderCatalogStatus::Fresh,
        approval_posture,
        kind: None,
        capabilities: None,
    };
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: studio(),
            event: ManagedEvent::ModelCatalog(ModelCatalog {
                providers: vec![
                    provider(
                        "claude",
                        vec![model_descriptor(
                            "claude",
                            "test-model",
                            "Test model",
                            true,
                            ModelAvailability::Available,
                        )],
                        Some(posture),
                    ),
                    provider("agent", vec![agent], None),
                ],
            }),
        })
        .expect("hear the remote's catalog");
}

#[test]
fn postures_past_the_limit_are_shown_and_not_chosen_and_neither_is_a_setting_past_it() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Routine)));
    studio_lists(
        &mut application,
        claude(ClaudePermissionMode::BypassPermissions),
    );
    open_session(&mut application, ROUTINE);
    invoke(&mut application, SemanticCommandId::ApprovalPostureOpen);
    let rows = rendered_application_rows_at(&application, 120, 24);
    let row = |label: &str| {
        rows.iter()
            .find(|row| row.contains(label))
            .unwrap_or_else(|| panic!("{label} is listed: {rows:?}"))
    };
    let capped = "· Capped at routine by studio";
    for allowed in ["mode: default", "mode: acceptEdits"] {
        assert!(!row(allowed).contains(capped), "{}", row(allowed));
    }
    for past in ["mode: dontAsk", "mode: bypassPermissions", "Follow server"] {
        assert!(row(past).contains(capped), "{}", row(past));
    }

    // Choosing one does nothing but leave it said; one within is taken.
    key(&mut application, KeyCode::Up);
    key(&mut application, KeyCode::Up);
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    for size in SIZES {
        let picker = said(&application, size);
        assert!(
            picker.contains("Follow server settings (reset)"),
            "{picker}"
        );
        assert!(picker.contains("Capped at routine by studio"), "{picker}");
    }
    key(&mut application, KeyCode::Down);
    assert!(matches!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::UpdateApprovalPosture { request, .. }
            if request.posture == Some(claude(ClaudePermissionMode::Default))
    ));
}

/// What a Server's Setting gives may be past the limit for all this side knows
/// where that Server has not told it, so it is not followed there; where nothing
/// limits this side it is followed as ever, and so is one a Session shows by
/// following it already.
#[test]
fn a_setting_not_known_here_is_not_followed_under_a_limit() {
    let follow = |grant, pinned| {
        let mut application = looking_at(Some(grant));
        let mut snapshot = open_session(&mut application, ROUTINE);
        snapshot.revision.0 += 1;
        if let Some(posture) = &mut snapshot.session.approval_posture {
            posture.pinned = pinned;
        }
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
            .expect("the session stands");
        invoke(&mut application, SemanticCommandId::ApprovalPostureOpen);
        application
    };

    let mut application = follow(limited_to(PostureCeiling::Routine), true);
    let picker = said(&application, (140, 40));
    assert!(
        picker.contains("Follow server settings (reset) · Not known to be within studio's limit"),
        "{picker}"
    );
    key(&mut application, KeyCode::Up);
    key(&mut application, KeyCode::Up);
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );

    for (grant, pinned) in [
        (PeerGrantPreset::Full.grant(), true),
        (limited_to(PostureCeiling::Routine), false),
    ] {
        let mut application = follow(grant, pinned);
        key(&mut application, KeyCode::Up);
        key(&mut application, KeyCode::Up);
        assert!(matches!(
            key(&mut application, KeyCode::Enter),
            ApplicationTransition::UpdateApprovalPosture { request, .. }
                if request.posture.is_none()
        ));
    }
}

#[test]
fn codex_without_a_sandbox_is_past_every_limit_and_its_other_rows_bring_it_down() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Contained)));
    let codex = |approval_policy, sandbox_mode| ApprovalPosture::Codex {
        approval_policy,
        sandbox_mode,
    };
    open_session(
        &mut application,
        codex(
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::DangerFullAccess,
        ),
    );
    invoke(&mut application, SemanticCommandId::ApprovalPostureOpen);
    let rows = rendered_application_rows_at(&application, 120, 24);
    let capped = rows
        .iter()
        .filter(|row| row.contains("Capped at contained by studio"))
        .collect::<Vec<_>>();
    assert!(
        capped.len() == 1 && capped[0].contains("Sandbox: danger-full-access"),
        "{rows:?}"
    );
    key(&mut application, KeyCode::Down);
    key(&mut application, KeyCode::Down);
    let transition = key(&mut application, KeyCode::Enter);
    let ApplicationTransition::UpdateApprovalPosture { request, .. } = transition else {
        panic!("a policy within the limit is taken: {transition:?}");
    };
    let Some(ApprovalPosture::Codex { sandbox_mode, .. }) = request.posture else {
        panic!("a codex posture: {request:?}");
    };
    assert_ne!(sandbox_mode, CodexSandboxMode::DangerFullAccess);
}

#[test]
fn a_limit_this_build_does_not_know_says_to_update_here() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Unknown)));
    open_session(&mut application, claude(ClaudePermissionMode::Default));
    invoke(&mut application, SemanticCommandId::ApprovalPostureOpen);
    let picker = said(&application, (140, 40));
    assert!(
        picker.contains("Update Shaman here to read this remote's posture limit"),
        "{picker}"
    );
    let lower = picker.to_lowercase();
    assert!(
        !lower.contains("version") && !lower.contains("floor"),
        "{picker}"
    );
}

#[test]
fn cycling_passes_over_what_is_past_the_limit_and_says_so_where_nothing_else_is_left() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Routine)));
    open_session(&mut application, ROUTINE);
    let mut posture = ROUTINE;
    for _ in 0..4 {
        let ApplicationTransition::UpdateApprovalPosture { request, .. } =
            invoke(&mut application, SemanticCommandId::ApprovalPostureCycle)
        else {
            panic!("there is another posture within the limit");
        };
        let next = request.posture.expect("a posture of its own");
        assert!(PostureCeiling::Routine.allows(&next), "{next:?}");
        assert_ne!(next, posture);
        posture = next;
        open_session(&mut application, posture.clone());
    }

    let mut application = looking_at(Some(limited_to(PostureCeiling::Ask)));
    open_session(&mut application, claude(ClaudePermissionMode::Default));
    assert_eq!(
        invoke(&mut application, SemanticCommandId::ApprovalPostureCycle),
        ApplicationTransition::Continue
    );
    assert!(said(&application, (140, 40)).contains("Error: Capped at ask by studio"));
}

#[test]
fn an_acp_providers_mode_is_not_chosen_where_work_has_a_limit() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Contained)));
    studio_lists(&mut application, ROUTINE);
    let mut snapshot = navigable_session_snapshot(SessionId::new(), Path::new("."), 1);
    snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("agent"),
        model: ModelId::new("agent-model"),
        options: Vec::new(),
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open the session");
    invoke(&mut application, SemanticCommandId::ModelOptions);
    let options = said(&application, (140, 40));
    assert!(
        options.contains("Requires unrestricted access on studio"),
        "{options}"
    );
    let narrow = said(&application, (80, 20));
    assert!(
        narrow.contains("Mode · plan · Requires unrestricted access on studio"),
        "{narrow}"
    );
    key(&mut application, KeyCode::Enter);
    assert_eq!(
        said(&application, (140, 40)),
        options,
        "its choices do not open"
    );

    grants(&mut application, PeerGrantPreset::Full.grant());
    assert!(!said(&application, (140, 40)).contains("Requires unrestricted"));
    key(&mut application, KeyCode::Enter);
    assert!(said(&application, (140, 40)).contains("code"));
}

#[test]
fn the_landing_says_the_posture_a_limit_leaves_of_the_setting() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Routine)));
    studio_lists(
        &mut application,
        claude(ClaudePermissionMode::BypassPermissions),
    );
    begins_with(
        &mut application,
        AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("test-model"),
            options: Vec::new(),
        },
    );
    let landing = said(&application, (140, 40));
    assert!(landing.contains("Accept edits (capped)"), "{landing}");

    grants(&mut application, PeerGrantPreset::Full.grant());
    let landing = said(&application, (140, 40));
    assert!(!landing.contains("capped"), "{landing}");
}

const ABOVE: &str = "This session's approval posture (Allow everything) exceeds your routine \
                     limit on studio. Lower it to send prompts.";

fn above_the_limit() -> (Application, SessionSnapshot) {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Routine)));
    let snapshot = open_session(
        &mut application,
        claude(ClaudePermissionMode::BypassPermissions),
    );
    (application, snapshot)
}

fn lowers(snapshot: &SessionSnapshot) -> ApplicationTransition {
    ApplicationTransition::UpdateApprovalPosture {
        session: SessionReference::new(studio(), snapshot.session.id),
        request: UpdateApprovalPostureRequest {
            posture: Some(ROUTINE),
        },
    }
}

#[test]
fn a_session_above_the_limit_takes_no_prompt_until_enter_lowers_it() {
    let (mut application, snapshot) = above_the_limit();
    assert_says(&application, ABOVE);
    assert_says(&application, "Lower this session to Accept edits · Enter");

    type_terminal_text(&mut application, "words worth keeping");
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "what is typed is not sent"
    );
    assert_says(&application, "words worth keeping");
    assert_says(&application, ABOVE);
    let text = said(&application, (140, 40));
    assert!(!text.contains("Accept edits · Enter"), "{text}");

    application
        .handle_terminal_event(crossterm::event::Event::Key(
            crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ))
        .expect("clear the draft");
    assert_eq!(key(&mut application, KeyCode::Enter), lowers(&snapshot));
    assert_eq!(
        invoke(
            &mut application,
            SemanticCommandId::ApprovalPostureLowerToCeiling
        ),
        lowers(&snapshot)
    );

    open_session(&mut application, ROUTINE);
    assert_says_nothing_of(&application, "Lower this session");
    type_terminal_text(&mut application, "go on");
    assert!(matches!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::AdmitPrompt { .. }
    ));
}

#[test]
fn pressing_the_banners_step_lowers_the_session() {
    for (width, height) in [(140, 40), (48, 24)] {
        let (mut application, snapshot) = above_the_limit();
        let frame = rendered_application_buffer(&application, width, height);
        let step = text_position(&frame, "Lower this session to Accept edits");
        assert!(
            buffer_rows(&frame)[usize::from(step.1) + 1].contains('┌'),
            "directly above the composer"
        );
        assert_eq!(left_click_at(&mut application, step), lowers(&snapshot));
    }
}

/// Has the open Session `snapshot` at work on its Turn, with `queued` waiting
/// behind it.
fn at_work(
    application: &mut Application,
    mut snapshot: SessionSnapshot,
    queued: Option<&str>,
) -> SessionSnapshot {
    snapshot.revision.0 += 1;
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot.turns[0].status = TurnStatus::Active;
    if let Some(text) = queued {
        snapshot.prompts.push(Prompt {
            id: PromptId::new(),
            text: text.to_owned(),
            delivery: PromptDelivery::Queue,
            admission_order: PromptOrder(9),
            status: PromptStatus::Pending,
            withdrawal: None,
            taken: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            author: None,
            refused_in: None,
        });
    }
    application
        .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
            snapshot.clone(),
        )))
        .expect("hear the session is at work");
    snapshot
}

fn command(application: &mut Application, command: CommandId) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Command(command))
        .expect("take a command")
}

/// What has nothing to do with sending goes on: a Turn at work is interrupted
/// above the limit as ever, and not where Sessions are only read.
#[test]
fn a_turn_above_the_limit_is_interrupted() {
    let (mut application, snapshot) = above_the_limit();
    let snapshot = at_work(&mut application, snapshot, None);
    command(&mut application, CommandId::RequestInterrupt);
    let transition = command(&mut application, CommandId::ConfirmInterrupt);
    let interrupts = |transition: &ApplicationTransition| match transition {
        ApplicationTransition::InterruptSession { session } => {
            session.session_id == snapshot.session.id
        }
        _ => false,
    };
    assert!(interrupts(&transition), "{transition:?}");

    grants(&mut application, PeerGrantPreset::Observe.grant());
    command(&mut application, CommandId::RequestInterrupt);
    assert_eq!(
        command(&mut application, CommandId::ConfirmInterrupt),
        ApplicationTransition::Continue
    );
}

/// A queued Prompt is sent no sooner above the limit, and is still taken back.
#[test]
fn a_queued_prompt_above_the_limit_is_not_promoted_and_is_cancelled() {
    let (mut application, snapshot) = above_the_limit();
    at_work(&mut application, snapshot, Some("wait your turn"));
    invoke(&mut application, SemanticCommandId::QueuedPromptsOpen);
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let refused = said(&application, (200, 40));
    assert!(
        refused.contains("Error: This session's approval posture"),
        "{refused}"
    );
    invoke(&mut application, SemanticCommandId::QueuedPromptsOpen);
    assert!(matches!(
        command(&mut application, CommandId::CancelSelectedPrompt),
        ApplicationTransition::CancelPrompt { .. }
    ));
}

/// A picker left open as its Remote comes to allow no change changes nothing.
#[test]
fn a_model_or_an_icon_chosen_as_changes_come_to_be_refused_is_not_asked_for() {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    let mut settings = EffectiveSettings::default();
    settings.appearance.show_icons = true;
    deliver_settings(&mut application, settings);
    let mut snapshot = open_session(&mut application, ROUTINE);
    studio_lists(&mut application, ROUTINE);
    let ApplicationTransition::ListModels(_) =
        invoke(&mut application, SemanticCommandId::ModelList)
    else {
        panic!("the models are listed");
    };
    grants(&mut application, PeerGrantPreset::Observe.grant());
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(said(&application, (200, 40)).contains(READ_ONLY));
    key(&mut application, KeyCode::Esc);

    grants(&mut application, PeerGrantPreset::Full.grant());
    snapshot.title = "Rename the widget".to_owned();
    snapshot.icon = Some("md-bug".to_owned());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open the session under an icon");
    let icon = text_position(
        &rendered_application_buffer(&application, 140, 40),
        "\u{f00e4}",
    );
    left_click_at(&mut application, icon);
    type_terminal_text(&mut application, "rust");
    grants(&mut application, PeerGrantPreset::Observe.grant());
    assert_eq!(
        key(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(said(&application, (200, 40)).contains(READ_ONLY));
}

/// And so are the Session's Approvals.
#[test]
fn an_approval_above_the_limit_is_still_answered() {
    let mut application = looking_at(Some(limited_to(PostureCeiling::Ask)))
        .with_intervention_arming_delay(std::time::Duration::ZERO);
    awaiting_an_approval(&mut application);
    assert_says(&application, "Accept");
    assert!(matches!(
        invoke(&mut application, SemanticCommandId::ApprovalAccept),
        ApplicationTransition::SubmitDecision { .. }
    ));
}

fn subagent(clamped: bool) -> Application {
    let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
    let mut snapshot = navigable_session_snapshot(SessionId::new(), Path::new("."), 1);
    snapshot.session.parent = Some(SessionId::new());
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ROUTINE,
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("open the subagent");
    application
}

#[test]
fn a_subagents_line_says_its_posture_and_whether_it_was_capped() {
    assert_says(&subagent(false), "Subagent session · Accept edits");
    assert_says_nothing_of(&subagent(false), "(capped)");
    assert_says(&subagent(true), "Subagent session · Accept edits (capped)");
}

#[test]
fn a_transcript_stands_under_a_banner_where_sessions_are_read_no_longer() {
    for (grant, banner) in [
        (
            PeerGrant::new([], PostureCeiling::Ask),
            "Access to studio is paused, so this session is no longer kept up to date here",
        ),
        (
            without(PeerCapability::SessionsRead),
            "Reading sessions is no longer allowed on studio, so this one is not kept up to date \
             here",
        ),
    ] {
        let mut application = looking_at(Some(PeerGrantPreset::Full.grant()));
        open_session(&mut application, ROUTINE);
        grants(&mut application, grant);
        assert_says(&application, banner);
        let text = said(&application, (140, 40));
        assert!(text.contains("Agent section 1"), "still read: {text}");
        assert!(!text.contains("unreachable"), "{text}");

        grants(&mut application, PeerGrantPreset::Full.grant());
        assert_says_nothing_of(&application, "kept up to date");
        assert_says(&application, "Type a prompt");
    }
}

/// Begins a Session on `studio` with `text`, and has it refused for `code`.
fn refused(text: &str, code: SessionErrorCode, error: &str) -> Application {
    let mut application = looking_at(None);
    landing_is_resolved(&mut application, &std::env::temp_dir());
    type_terminal_text(&mut application, text);
    let ApplicationTransition::CreateSession(request) = key(&mut application, KeyCode::Enter)
    else {
        panic!("a session is begun");
    };
    application
        .handle_event(ApplicationEvent::SessionCreationFailed {
            prompt_id: request.prompt.id,
            code: Some(code),
            error: error.to_owned(),
        })
        .expect("hear it is refused");
    application
}

/// Where a Server newer than this build refuses for what this build cannot
/// name, what it says is said as it says it.
#[test]
fn a_session_a_remote_does_not_let_this_side_begin_offers_no_retry_and_gives_the_prompt_back() {
    let newer = "Opening terminals is not allowed on that server.";
    let application = refused(
        "begin something",
        SessionErrorCode::PeerCapabilityRequired,
        newer,
    );
    assert_says(&application, newer);
    let text = said(&application, (140, 40));
    assert!(!text.contains("retry"), "{text}");
    let rows = rendered_application_rows_at(&application, 140, 40);
    assert!(
        rows.iter().any(|row| row.contains("│ begin something")),
        "the prompt is the draft's again: {rows:?}"
    );

    let application = refused("begin something", SessionErrorCode::Other, "it broke");
    assert_says(&application, "it broke");
    assert!(said(&application, (140, 40)).contains("Enter to retry"));
}

#[test]
fn palette_cannot_change_a_read_only_session_or_a_subagents_model_options() {
    let mut observed = looking_at(Some(PeerGrantPreset::Observe.grant()));
    open_session(&mut observed, ROUTINE);
    for (mut app, query, reason) in [
        (observed, "rename session", "Read-only access"),
        (subagent(false), "/options", "A subagent's model"),
    ] {
        invoke(&mut app, SemanticCommandId::CommandPaletteOpen);
        type_terminal_text(&mut app, query);
        let frame = said(&app, (100, 24));
        assert!(frame.contains(reason), "{frame}");
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            ApplicationTransition::Continue
        );
        assert!(said(&app, (100, 24)).contains("Command palette"));
    }
}

#[test]
fn paused_composer_keeps_an_inline_invite_private() {
    let mut app = looking_at(Some(PeerGrantPreset::Full.grant()));
    type_terminal_text(&mut app, "words worth keeping");
    grants(&mut app, PeerGrant::new([], PostureCeiling::Ask));
    type_terminal_text(&mut app, "/pair secret-argument");
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert_says(&app, "Paste again");
    assert_says_nothing_of(&app, "secret-argument");
    key(&mut app, KeyCode::Esc);
    grants(&mut app, PeerGrantPreset::Full.grant());
    assert_says(&app, "words worth keeping");
}
