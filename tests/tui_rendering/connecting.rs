//! The connecting user's `/connect` command and Pairing surfaces.

use shaman::tui::ServeRequest;
use shaman_client_model::access::{PeerAnswer, PeerAsk};
use std::collections::HashSet;

use crate::tui_rendering::support::{
    PANDA, fixture_instance_id, model_descriptor, navigable_session_snapshot, ready_health,
    rendered_application_rows, rendered_application_rows_at, text_on, type_terminal_text,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Color;
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        AgentSelection, InvitePreview, LandingChoice, LandingMachine, ModelAvailability,
        ModelCatalog, ModelId, Origin, PeerGrantPreset, PreparedInvite, ProviderCatalogStatus,
        ProviderId, ProviderModelCatalog, RedeemInviteRequest, Relay, RelayListing, RelayState,
        Remote, RemoteHealth, RemoteRemoval, RemoteStatus, Session, SessionCreated, SessionId,
        SessionListItem, SessionReference, SessionStatus, SessionSummary, SessionTimestamp,
        UnreachableReason, Way, Workspace,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, ConnectRequest,
        SemanticCommandId, WorkspaceResolutionSurface,
    },
};

#[test]
fn choosing_a_remote_names_it_beside_the_workspace_on_landing_and_in_the_session_header() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();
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
        .unwrap();

    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("This machine"));
    assert!(picker.contains("studio  Available"));

    press(&mut application, KeyCode::Down);
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::MoveLanding {
            origin: Origin::Remote("studio".to_owned()),
            catalog_origins: HashSet::from([Origin::Remote("studio".to_owned())]),
        }
    );

    let landing = rendered_application_rows(&application).join("\n");
    assert!(!landing.contains("Begin on"));
    let rows = landing.lines().collect::<Vec<_>>();
    let composer_bottom = rows.iter().position(|row| row.contains('└')).unwrap();
    let beneath = rows[composer_bottom + 1].trim();
    assert!(beneath.starts_with("On studio · "), "{beneath}");
    assert!(
        !beneath.contains("Workspace"),
        "none is named yet: {beneath}"
    );
    assert!(!rows.last().unwrap().contains("studio"));
    type_terminal_text(&mut application, "draft");
    application
        .handle_event(ApplicationEvent::SessionOperationFailed {
            asked_from: None,
            error: "refused".into(),
        })
        .unwrap();
    for width in [28, 43, 80] {
        let compact = rendered_application_rows_at(&application, width, 5);
        let rendered = compact.join("\n");
        assert!(rendered.contains("draft"), "{rendered}");
        assert!(rendered.contains("refused"), "{rendered}");
        assert!(rendered.contains("On studio · "), "{rendered}");
    }

    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .unwrap();
    let session = rendered_application_rows(&application).join("\n");
    assert!(
        session.lines().next().unwrap().contains("studio · ."),
        "{session}"
    );
    assert!(!session.contains("Shaman"), "{session}");
    for width in [28, 43] {
        let narrow = rendered_application_rows_at(&application, width, 20);
        assert!(narrow[0].contains("studio"), "width {width}: {narrow:?}");
    }
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ServerShutdown(
            shaman::protocol::ServerShutdown {
                instance_id: fixture_instance_id(),
                reason: shaman::protocol::ShutdownReason::Manual,
            },
        )))
        .unwrap();
    let failed = rendered_application_rows_at(&application, 28, 20);
    assert!(failed[0].contains("studio"), "{failed:?}");

    let ApplicationTransition::ListModels(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ModelList,
        )))
        .unwrap()
    else {
        panic!("opening the model picker asks the remote for its models");
    };
    assert_eq!(request.origin(), &Origin::Remote("studio".to_owned()));
}

#[test]
fn a_transient_remote_drop_reconnects_over_the_existing_view_and_preserves_its_composer() {
    let mut application = application_looking_at_studio();
    let session_id = SessionId::new();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();
    type_terminal_text(&mut application, "unfinished thought");

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: Origin::Remote("studio".to_owned()),
            event: ManagedEvent::Recovering(shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_millis(5),
                unreachable: None,
            }),
        })
        .unwrap();
    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(Origin::Remote(
            "studio".to_owned(),
        )))
        .unwrap();

    // The loss is the Remote's own: it is said above the composer and nowhere
    // else, and the whole frame goes on being the reader's.
    let dropped = rendered_application_rows(&application).join("\n");
    assert!(!dropped.contains("Reconnecting to Shaman…"), "{dropped}");
    assert!(dropped.contains("studio is unreachable"), "{dropped}");

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: Origin::Remote("studio".to_owned()),
            event: ManagedEvent::RemoteRecovered,
        })
        .unwrap();
    let recovered = rendered_application_rows(&application).join("\n");
    assert!(recovered.contains("unfinished thought"));
    assert!(recovered.contains("studio ·"));
    assert!(!recovered.contains("is unreachable"));
}

#[test]
fn a_revoked_remote_returns_to_the_local_landing_with_the_session_composer_recovered() {
    let mut application = application_looking_at_studio();
    let session_id = SessionId::new();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();
    type_terminal_text(&mut application, "words worth keeping");
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::AdmitPrompt { .. }
    ));

    assert_eq!(
        application
            .handle_event(ApplicationEvent::OriginCatalog {
                origin: Origin::Remote("studio".to_owned()),
                event: ManagedEvent::RemoteFailed {
                    status: RemoteStatus::Revoked,
                    message: "Remote revoked this pairing".to_owned(),
                },
            })
            .unwrap(),
        ApplicationTransition::MoveLanding {
            origin: Origin::Local,
            catalog_origins: HashSet::new(),
        }
    );

    let landing = rendered_application_rows(&application).join("\n");
    assert!(landing.contains("words worth keeping"));
    assert!(landing.contains("Remote revoked this pairing"));
    assert!(!landing.contains("studio ·"));
}

#[test]
fn choosing_local_again_restores_the_local_landing_and_workspace() {
    let local_workspace = std::env::current_dir().expect("read local workspace");
    let mut application =
        super::support::access_ready(Application::new(&local_workspace, Default::default()));
    super::support::last_chosen(
        &mut application,
        &[(
            Origin::Local,
            &Workspace::directory(local_workspace.clone()),
        )],
    );
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();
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
        .unwrap();
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);

    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();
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
        .unwrap();
    press(&mut application, KeyCode::Up);

    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::MoveLanding {
            origin: Origin::Local,
            catalog_origins: HashSet::new(),
        }
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("studio ·")
    );

    super::support::landing_server_answers(
        &mut application,
        shaman::protocol::ResolvedWorkspace::directory(local_workspace.clone()),
    );
    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SessionList,
        )))
        .unwrap()
    else {
        panic!("the local picker asks the local server for its sessions");
    };
    assert_eq!(request.origin(), &Origin::Local);
    assert_eq!(
        request.scope(),
        &shaman::tui::SessionListScope::CurrentWorkspace((local_workspace).into())
    );
}

#[test]
fn a_pushed_catalog_names_the_landing_model_without_opening_the_picker() {
    let selection = AgentSelection {
        provider: ProviderId::new("generic-provider"),
        model: ModelId::new("native-model-id"),
        options: Vec::new(),
    };
    let mut application = super::support::access_application();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(fixture_instance_id(), 42_424)
                .with_new_session_agent_selection(Some(selection)),
        )))
        .expect("restore the local landing selection");
    application = super::support::access_ready(application);
    let before = rendered_application_rows_at(&application, 100, 16).join("\n");
    assert!(
        before.contains("native-model-id"),
        "with no catalog the model goes by its wire identifier: {before}"
    );

    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("generic-provider"),
                    display_name: "Generic provider".to_owned(),
                    models: vec![model_descriptor(
                        "generic-provider",
                        "native-model-id",
                        "Friendly model",
                        true,
                        ModelAvailability::Available,
                    )],
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: None,
                    capabilities: None,
                }],
            },
        )))
        .expect("take in the pushed model catalog");

    let after = rendered_application_rows_at(&application, 100, 16).join("\n");
    assert!(
        after.contains("Friendly model"),
        "the pushed catalog names the model in the header: {after}"
    );
    assert!(!after.contains("native-model-id"));
}

#[test]
fn a_model_is_called_what_the_latest_catalog_calls_it_across_landing_moves() {
    let selection = AgentSelection {
        provider: ProviderId::new("generic-provider"),
        model: ModelId::new("native-model-id"),
        options: Vec::new(),
    };
    let mut application = super::support::access_application();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(fixture_instance_id(), 42_424)
                .with_new_session_agent_selection(Some(selection)),
        )))
        .expect("restore the local landing selection");
    application = super::support::access_ready(application);
    let ApplicationTransition::ListModels(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ModelList,
        )))
        .expect("open the local model picker")
    else {
        panic!("opening the model picker should request the catalog");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("generic-provider"),
                    display_name: "Generic provider".to_owned(),
                    models: vec![model_descriptor(
                        "generic-provider",
                        "native-model-id",
                        "Friendly model",
                        true,
                        ModelAvailability::Available,
                    )],
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: None,
                    capabilities: None,
                }],
            },
        })
        .expect("load the local model catalog");
    press(&mut application, KeyCode::Esc);

    turn_to_studio(&mut application);
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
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
        .unwrap();
    press(&mut application, KeyCode::Up);
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::MoveLanding {
            origin: Origin::Local,
            catalog_origins: HashSet::from([Origin::Remote("studio".to_owned())]),
        }
    );

    let local_again = rendered_application_rows_at(&application, 100, 16).join("\n");
    assert!(
        local_again.contains("Friendly model"),
        "returning to the landing keeps the name its catalog gave the model: {local_again}"
    );
    assert!(!local_again.contains("native-model-id"));
}

#[test]
fn choosing_the_current_landing_only_closes_the_picker() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();

    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "selecting Local while already local must not detach the current session stream"
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Begin on")
    );
}

#[test]
fn equal_session_ids_in_different_origins_keep_separate_drafts() {
    let session_id = SessionId::new();
    let mut application = super::support::access_application();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "local-only draft".to_owned(),
        )))
        .unwrap();

    turn_to_studio(&mut application);
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("local-only draft")
    );

    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
    press(&mut application, KeyCode::Up);
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::MoveLanding {
            origin: Origin::Local,
            catalog_origins: HashSet::from([Origin::Remote("studio".to_owned())]),
        }
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("local-only draft")
    );
}

#[test]
fn a_remote_catalog_change_refreshes_the_remote_sidebar() {
    let mut application = super::support::access_application();
    turn_to_studio(&mut application);
    super::support::reveal_sidebar_listing(
        &mut application,
        &Origin::Remote("studio".to_owned()),
        Vec::new(),
    );

    let ApplicationTransition::ListSessions(refresh) = application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: Origin::Remote("studio".to_owned()),
            event: ManagedEvent::SessionCreated(SessionCreated {
                session_id: SessionId::new(),
            }),
        })
        .unwrap()
    else {
        panic!("a remote catalog change refreshes the visible sidebar");
    };
    assert_eq!(refresh.origin(), &Origin::Remote("studio".to_owned()));
}

/// A Workspace chosen on a Remote resolves there, and a fresh Landing
/// asked for meanwhile lets go of it: its answer arriving late moves nothing.
#[test]
fn a_fresh_landing_lets_go_of_a_remote_workspace_still_resolving() {
    let mut application = super::support::access_application();
    turn_to_studio(&mut application);
    let ApplicationTransition::ListWorkspaces(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::WorkspaceList,
        )))
        .unwrap()
    else {
        panic!("opening the workspace picker asks its server for its workspaces");
    };
    let remote_only = std::path::PathBuf::from("remote-only-workspace");
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: crate::tui_rendering::support::workspace_listing(vec![Workspace::directory(
                remote_only.clone(),
            )]),
        })
        .unwrap();
    let ApplicationTransition::DetachSessionAndResolveWorkspace {
        origin, request_id, ..
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("choosing a workspace asks its server to resolve it");
    };
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::SessionNew,
            )))
            .unwrap(),
        ApplicationTransition::DetachSession
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::WorkspaceResolved {
                origin,
                surface: WorkspaceResolutionSurface::WorkspacePicker,
                request_id,
                result: Ok(shaman::protocol::ResolvedWorkspace::directory(
                    remote_only.clone()
                )),
            })
            .unwrap(),
        ApplicationTransition::Continue
    );

    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SessionList,
        )))
        .unwrap()
    else {
        panic!("opening the session picker asks for sessions");
    };
    assert_ne!(
        request.scope(),
        &shaman::tui::SessionListScope::CurrentWorkspace((remote_only).into())
    );
}

/// A machine chosen with no Workspace is begun on in the clone it lists of the
/// repository the Landing leaves. Until it lists one the Landing says it is
/// being found and holds a prompt, and a Workspace chosen meanwhile stands.
#[test]
fn a_machine_chosen_is_begun_on_in_its_clone_of_the_repository_left() {
    let clone = |name: &str| {
        let mut workspace =
            Workspace::directory(crate::tui_rendering::support::named_workspace_path(name));
        workspace.repository = Some(Box::new(shaman::protocol::Repository {
            id: shaman::protocol::RepositoryId(name.to_owned()),
            system: "git".to_owned(),
            metadata_directory: workspace.path.join(".git"),
            location: shaman::protocol::RepositoryLocation::Main {
                root: workspace.path.clone(),
            },
            availability: shaman::protocol::SourceControlAvailability::Available,
            capabilities: shaman::protocol::SourceControlCapabilities::discovery_only(),
            origin_url: Some("git@host:acme/widget.git".to_owned()),
        }));
        workspace
    };
    let lists = |application: &mut Application, workspaces| {
        application
            .handle_event(ApplicationEvent::OriginCatalog {
                origin: Origin::Remote("studio".to_owned()),
                event: ManagedEvent::WorkspaceListing(
                    crate::tui_rendering::support::workspace_listing(workspaces),
                ),
            })
            .expect("list the workspaces there");
    };
    for chosen_meanwhile in [false, true] {
        let mut application = super::support::access_application();
        super::support::workspace_is_chosen(&mut application, &clone("here"));
        application.take_asked_again();
        turn_to_studio(&mut application);
        assert!(application.client_model().landing_is_being_found());
        type_terminal_text(&mut application, "Steady the menu");
        assert_eq!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue
        );
        let held = rendered_application_rows(&application).join("\n");
        assert!(
            held.contains("The workspace is still resolving; this waits until its server answers"),
            "{held}"
        );

        application.take_asked_again();
        lists(
            &mut application,
            vec![
                Workspace::directory(crate::tui_rendering::support::named_workspace_path("notes")),
                clone("there"),
            ],
        );
        if chosen_meanwhile {
            let notes =
                Workspace::directory(crate::tui_rendering::support::named_workspace_path("notes"));
            super::support::workspace_is_chosen(&mut application, &notes);
        }
        super::support::landing_server_answers(
            &mut application,
            shaman::protocol::ResolvedWorkspace {
                workspace: clone("there"),
                ..shaman::protocol::ResolvedWorkspace::directory(clone("there").path)
            },
        );
        let landing = rendered_application_rows(&application).join("\n");
        assert!(!landing.contains("still resolving"), "{landing}");
        assert!(landing.contains("Steady the menu"), "{landing}");
        let stands = &application.client_model().landing().workspace().path;
        let named = if chosen_meanwhile { "notes" } else { "there" };
        assert!(stands.ends_with(named), "{stands:?}");
    }
}

#[test]
fn a_remote_session_row_carries_its_origin_into_its_attach() {
    let mut application = super::support::access_application();
    turn_to_studio(&mut application);

    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SessionList,
        )))
        .unwrap()
    else {
        panic!("opening the picker asks the remote for its sessions");
    };
    assert_eq!(request.origin(), &Origin::Remote("studio".to_owned()));
    let session_id = SessionId::new();
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: vec![SessionListItem::Readable(Box::new(SessionSummary {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                checkout_state: None,
                session: Session {
                    pending_move: None,
                    checkout: None,
                    context_fill: None,
                    prompt_cache: None,
                    id: session_id,
                    execution_directory: shaman::protocol::ExecutionDirectory { path: ".".into() },
                    workspace: Workspace::directory(".".into()),
                    agent_selection: None,
                    agent_selection_availability: ModelAvailability::Available,
                    approval_posture: None,
                    status: SessionStatus::Idle,
                    working_since: None,
                    monitoring_since: None,
                    parent: None,
                    remote_parent: None,
                },
                title: "Remote work".to_owned(),
                title_pending: false,
                icon: None,
                settled_at: None,
                standing_inputs: Default::default(),
                total_usage: None,
                own_cost: None,
                created_at: SessionTimestamp(1),
                updated_at: SessionTimestamp(2),
            }))],
        })
        .unwrap();

    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::ViewAndAttachSession(SessionReference {
            origin: Origin::Remote("studio".to_owned()),
            session_id,
        })
    );
}

#[test]
fn a_remote_workspace_pick_is_validated_by_that_remote() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();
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
        .unwrap();
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);

    let ApplicationTransition::ListWorkspaces(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::WorkspaceList,
        )))
        .unwrap()
    else {
        panic!("opening the workspace picker asks the remote for its workspaces");
    };
    let remote_only = std::env::current_dir()
        .expect("read fixture root")
        .join("path-that-exists-only-on-the-remote");
    application
        .handle_event(ApplicationEvent::WorkspacesListed {
            request,
            listing: crate::tui_rendering::support::workspace_listing(vec![Workspace::directory(
                remote_only.clone(),
            )]),
        })
        .unwrap();

    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::DetachSessionAndResolveWorkspace {
            origin: Origin::Remote("studio".to_owned()),
            request_id: 1,
            request: shaman::protocol::ResolveWorkspaceRequest {
                checkout_id: None,
                remembered_execution_directory: None,
                workspace_id: Some(shaman::protocol::WorkspaceId::directory(&remote_only)),
                base: None,
                path: remote_only,
            },
        }
    );
}

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    press_with(application, code, KeyModifiers::NONE)
}

fn application_looking_at_studio() -> Application {
    let mut application = super::support::access_application();
    turn_to_studio(&mut application);
    application
}

fn studio_remote() -> Remote {
    Remote {
        edit_revision: Default::default(),
        name: "studio".to_owned(),
        fingerprint: "studio-fingerprint".to_owned(),
        ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    }
}

fn open_connect(application: &mut Application) {
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ConnectOpen,
        )))
        .expect("open the Connect picker");
}

pub(super) fn turn_to_studio(application: &mut Application) {
    turn_to(application, "studio");
}

/// Has `application` told of studio, and of no other Remote.
pub(super) fn hear_studio(application: &mut Application) {
    if !application.client_model().access_reading().ready {
        crate::support::drawn::access_snapshot(application);
    }
    hear_remotes(application, vec![studio_remote()]);
}

/// Answers `/connect`'s own asking, with studio alone.
pub(super) fn list_studio(application: &mut Application) {
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
}

pub(super) fn turn_to(application: &mut Application, name: &str) {
    let named = || Remote {
        name: name.to_owned(),
        ..studio_remote()
    };
    if !application.client_model().access_reading().ready {
        crate::support::drawn::access_snapshot(application);
    }
    hear_remotes(application, vec![named()]);
    open_connect(application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![named()]))
        .unwrap();
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: name.to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                status: RemoteStatus::Available,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .unwrap();
    press(application, KeyCode::Down);
    assert_eq!(
        press(application, KeyCode::Enter),
        ApplicationTransition::MoveLanding {
            origin: Origin::Remote(name.to_owned()),
            catalog_origins: HashSet::from([Origin::Remote(name.to_owned())]),
        }
    );
    assert_eq!(
        application.take_asked_again(),
        [ApplicationTransition::RememberLandingChoice(
            LandingChoice::Machine(LandingMachine::Remote {
                fingerprint: studio_remote().fingerprint,
            })
        )],
        "the machine chosen is remembered"
    );
}

/// Opens `/connect` with studio reading `status` and chooses it.
fn choose_studio_reading(
    application: &mut Application,
    status: RemoteStatus,
) -> ApplicationTransition {
    let remote = Remote {
        status,
        ..studio_remote()
    };
    hear_remotes(application, vec![remote.clone()]);
    open_connect(application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![remote]))
        .unwrap();
    press(application, KeyCode::Down);
    press(application, KeyCode::Enter)
}

/// A Remote out of reach is chosen like any other: the Landing goes there and
/// says so.
#[test]
fn a_remote_that_cannot_be_reached_can_be_begun_on() {
    let mut application = super::support::access_application();
    assert_eq!(
        choose_studio_reading(&mut application, RemoteStatus::Unavailable),
        ApplicationTransition::MoveLanding {
            origin: Origin::Remote("studio".to_owned()),
            catalog_origins: HashSet::from([Origin::Remote("studio".to_owned())]),
        }
    );
    let studio = Origin::Remote("studio".to_owned());
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: studio.clone(),
            event: ManagedEvent::Recovering(shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_millis(5),
                unreachable: None,
            }),
        })
        .unwrap();
    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(studio))
        .unwrap();
    let landing = rendered_application_rows(&application).join("\n");
    assert!(landing.contains("On studio · "), "{landing}");
    assert!(landing.contains("studio is unreachable"), "{landing}");
}

/// Studio, asked again as it was chosen, answers as of `answered`, or could not
/// be asked.
fn studio_answers(
    application: &mut Application,
    answered: Option<RemoteStatus>,
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::ChosenRemoteAnswered {
            fingerprint: studio_remote().fingerprint,
            answered,
        })
        .unwrap()
}

fn asks_studio_again(transition: &ApplicationTransition) -> bool {
    matches!(
        transition,
        ApplicationTransition::AskChosenRemote { name, .. } if name == "studio"
    )
}

/// The list stands open, saying `why` studio can't be begun on, until the next
/// key takes that away.
fn refused_on_the_list(application: &mut Application, why: &str) {
    let refused = rendered_application_rows_at(application, 120, 30).join("\n");
    assert!(refused.contains("Begin on"), "the list stays: {refused}");
    assert!(refused.contains("This machine [current]"), "{refused}");
    assert!(refused.contains(why), "{refused}");
    assert!(!refused.contains("version"), "{refused}");
    assert_eq!(application.client_model().landing_origin(), &Origin::Local);

    press(application, KeyCode::Up);
    let list = rendered_application_rows_at(application, 120, 30).join("\n");
    assert!(list.contains("Begin on"), "the list is still open: {list}");
    assert!(!list.contains(why), "it no longer says why: {list}");
}

#[test]
fn a_remote_that_ended_the_pairing_is_refused_where_it_was_chosen() {
    let mut application = super::support::access_application();
    assert_eq!(
        choose_studio_reading(&mut application, RemoteStatus::Revoked),
        ApplicationTransition::Continue,
        "it is not asked again"
    );
    refused_on_the_list(&mut application, "studio removed this machine.");
}

/// A Remote one side was too old for is asked again as it is chosen, and
/// refused by what it answers, not by what was last known of it.
#[test]
fn a_remote_too_old_is_asked_again_and_refused_as_it_answers() {
    for (known, answered, why) in [
        (
            RemoteStatus::Behind,
            RemoteStatus::Behind,
            "studio runs an older Shaman.",
        ),
        (
            RemoteStatus::Behind,
            RemoteStatus::Ahead,
            "Update Shaman on this machine to reach studio.",
        ),
        (
            RemoteStatus::Ahead,
            RemoteStatus::Revoked,
            "studio removed this machine.",
        ),
    ] {
        let mut application = super::support::access_application();
        let asked = choose_studio_reading(&mut application, known);
        assert!(asks_studio_again(&asked), "{asked:?}");
        let checking = rendered_application_rows_at(&application, 120, 30).join("\n");
        assert!(checking.contains("studio  Checking…"), "{checking}");
        assert_eq!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::Continue,
            "once is enough"
        );

        assert_eq!(
            studio_answers(&mut application, Some(answered)),
            ApplicationTransition::Continue
        );
        refused_on_the_list(&mut application, why);
    }
}

#[test]
fn a_remote_updated_since_is_begun_on_as_it_answers() {
    for known in [RemoteStatus::Behind, RemoteStatus::Ahead] {
        let mut application = super::support::access_application();
        choose_studio_reading(&mut application, known);
        assert_eq!(
            studio_answers(&mut application, Some(RemoteStatus::Available)),
            ApplicationTransition::MoveLanding {
                origin: Origin::Remote("studio".to_owned()),
                catalog_origins: HashSet::from([Origin::Remote("studio".to_owned())]),
            }
        );
        let landing = rendered_application_rows(&application).join("\n");
        assert!(!landing.contains("Begin on"), "{landing}");
        assert!(landing.contains("On studio"), "{landing}");
    }
}

/// Where the check can't be made, what was last known of the Remote says why.
#[test]
fn a_remote_too_old_that_could_not_be_asked_is_refused_by_what_was_known() {
    let mut application = super::support::access_application();
    choose_studio_reading(&mut application, RemoteStatus::Behind);
    studio_answers(&mut application, None);
    refused_on_the_list(&mut application, "studio runs an older Shaman.");
}

#[test]
fn an_answer_to_a_choice_let_go_of_moves_nothing() {
    let closed = |application: &mut Application| {
        press(application, KeyCode::Esc);
    };
    let reopened = |application: &mut Application| {
        press(application, KeyCode::Esc);
        open_connect(application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
                status: RemoteStatus::Behind,
                ..studio_remote()
            }]))
            .unwrap();
    };
    let chose_this_machine = |application: &mut Application| {
        press(application, KeyCode::Up);
        press(application, KeyCode::Enter);
    };
    let let_go: [&dyn Fn(&mut Application); 3] = [&closed, &reopened, &chose_this_machine];
    for (at, let_go) in let_go.into_iter().enumerate() {
        let mut application = super::support::access_application();
        choose_studio_reading(&mut application, RemoteStatus::Behind);
        let_go(&mut application);
        assert_eq!(
            studio_answers(&mut application, Some(RemoteStatus::Available)),
            ApplicationTransition::Continue,
            "{at}"
        );
        assert_eq!(
            application.client_model().landing_origin(),
            &Origin::Local,
            "{at}"
        );
    }
}

/// That the Landing stands on a machine is said where the row has room for it,
/// before what is cut as it runs out.
#[test]
fn the_machine_stood_on_is_marked_however_long_its_row() {
    let mut application = application_looking_at_studio();
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Err("nothing answered there however long it was waited on ".repeat(4)),
        })
        .unwrap();
    let picker = rendered_application_rows(&application).join("\n");
    assert!(
        picker.contains("studio [current]  Unavailable · nothing answered"),
        "{picker}"
    );
}

/// The list opens at the machine the Landing stands on and marks it, and
/// choosing it out of a Session shows the Landing without moving it.
#[test]
fn choosing_the_machine_begun_on_already_leaves_a_session_for_the_landing() {
    let mut application = application_looking_at_studio();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(SessionId::new(), std::path::Path::new("."), 1),
        ))
        .unwrap();
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
    let picker = rendered_application_rows(&application);
    let row = |named: &str| {
        picker
            .iter()
            .find(|row| row.contains(named))
            .unwrap_or_else(|| panic!("{named}: {picker:#?}"))
    };
    assert!(row("studio [current]").contains("› studio"), "{picker:#?}");
    assert!(!row("This machine").contains("[current]"), "{picker:#?}");

    press(&mut application, KeyCode::Enter);
    let landing = rendered_application_rows(&application).join("\n");
    assert!(landing.contains("On studio · "), "{landing}");
    assert_eq!(
        application.client_model().landing_origin(),
        &Origin::Remote("studio".to_owned())
    );
}

#[test]
fn paired_remote_picker_shows_each_pairing_status() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    let remote = |name: &str| Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: format!("{name}-fingerprint"),
        ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![
            remote("studio"),
            remote("old"),
            remote("newer"),
            remote("revoked"),
            remote("offline"),
        ]))
        .unwrap();
    // Opening `/connect` is strictly passive (ADR-0124, #1176): no automatic
    // probing runs until the user asks to check connectivity with `c`.
    let passive = rendered_application_rows(&application).join("\n");
    assert!(!passive.contains("Checking…"), "{passive}");
    assert!(passive.contains("studio  Available"), "{passive}");

    press(&mut application, KeyCode::Down);
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CheckRemoteConnectivity("studio".to_owned(), 1)
    );
    // Pressing `c` again while in flight coalesces rather than starting a second check.
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Checking…")
    );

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
        .unwrap();
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "old".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: Some(27),
                status: RemoteStatus::Behind,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .unwrap();
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "newer".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: Some(900),
                status: RemoteStatus::Ahead,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .unwrap();
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "revoked".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Revoked,
                unreachable: None,
                wrong_pin: false,
                host: None,
            }),
        })
        .unwrap();
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "offline".to_owned(),
            result: Err("could not reach remote".to_owned()),
        })
        .unwrap();

    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("studio  Available"));
    // Each side too far from the other names the side to update, in words
    // that say nothing of versions.
    assert!(
        picker.contains("old  Too old · update Shaman there"),
        "{picker}"
    );
    assert!(
        picker.contains("newer  Too new for this Shaman · update Shaman here"),
        "{picker}"
    );
    assert!(!picker.contains("Protocol") && !picker.to_lowercase().contains("version"));
    assert!(picker.contains("revoked  Revoked"));
    assert!(picker.contains("offline  Unavailable · could not reach remote"));
}

/// Rendered rows at `width` as one run of prose, each trimmed of what frames
/// it.
fn prose_at(application: &Application, width: u16) -> String {
    rendered_application_rows_at(application, width, 20)
        .iter()
        .map(|row| row.trim().trim_matches('│').trim())
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_remote_its_relay_joins_nothing_more_for_names_the_cap_on_its_row_and_says_why_beneath() {
    for width in [80, 64, 48] {
        let mut application = super::support::access_application();
        open_connect(&mut application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
                edit_revision: Default::default(),
                name: "workstation".to_owned(),
                fingerprint: "workstation-fingerprint".to_owned(),
                ways: vec![Way::Relay("https://relay.company.example".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }]))
            .unwrap();
        application
            .handle_event(ApplicationEvent::RemoteProbed {
                name: "workstation".to_owned(),
                result: Ok(RemoteHealth {
                    protocol_version: None,
                    status: RemoteStatus::Unavailable,
                    unreachable: Some(UnreachableReason::RelayCapReached {
                        relay: "https://relay.company.example".to_owned(),
                        limit: 256,
                    }),
                    wrong_pin: false,
                    host: None,
                }),
            })
            .unwrap();
        let rows = rendered_application_rows_at(&application, width, 20);
        let row = rows
            .iter()
            .find(|row| row.contains("workstation"))
            .unwrap_or_else(|| panic!("list the remote: {rows:?}"));
        if width >= 64 {
            assert!(
                row.contains("workstation  Unavailable · Relay cap reached: 256 joined"),
                "the row names the cap before anything else: {rows:?}"
            );
        }

        press(&mut application, KeyCode::Down);
        let picker = prose_at(&application, width);
        assert!(
            picker.contains(
                "Your account has reached the relay's cap of 256 connections joined at once at \
                 https://relay.company.example, so it joins no more until one ends; ask the \
                 relay's operator to raise the cap if that is too few"
            ),
            "the selected remote says why in full at {width} columns: {picker}"
        );
        assert!(
            width < 80
                || picker.contains(
                    "↑↓ choose · c check · v details · a pair another · e edit · x remove · Esc close"
                ),
            "{picker}"
        );
    }
}

#[test]
fn a_remote_its_relay_joins_under_another_account_says_so_on_its_row_and_why_beneath() {
    for width in [80, 64, 48] {
        let mut application = super::support::access_application();
        open_connect(&mut application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
                edit_revision: Default::default(),
                name: "workstation".to_owned(),
                fingerprint: "workstation-fingerprint".to_owned(),
                ways: vec![Way::Relay("https://relay.company.example".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }]))
            .unwrap();
        application
            .handle_event(ApplicationEvent::RemoteProbed {
                name: "workstation".to_owned(),
                result: Ok(RemoteHealth {
                    protocol_version: None,
                    status: RemoteStatus::Unavailable,
                    unreachable: Some(UnreachableReason::RelayDifferentAccounts {
                        relay: "https://relay.company.example".to_owned(),
                        account: Box::new(shaman::protocol::RelayAccount {
                            provider: "github".to_owned(),
                            username: "octocat".to_owned(),
                        }),
                    }),
                    wrong_pin: false,
                    host: None,
                }),
            })
            .unwrap();
        let rows = rendered_application_rows_at(&application, width, 20);
        let row = rows
            .iter()
            .find(|row| row.contains("workstation"))
            .unwrap_or_else(|| panic!("list the remote: {rows:?}"));
        if width >= 64 {
            assert!(
                row.contains("workstation  Unavailable · Accounts differ at"),
                "the row says the accounts differ before anything else: {rows:?}"
            );
        }

        press(&mut application, KeyCode::Down);
        let picker = prose_at(&application, width);
        assert!(
            picker.contains(
                "Accounts differ at the relay at https://relay.company.example: this server is \
                 logged in there as octocat (github) and the remote under another account, and a \
                 relay joins only servers logged in under the same one, so log this server in \
                 there as the user the remote is logged in as, or pair the two directly"
            ),
            "the selected remote says why in full at {width} columns: {picker}"
        );
    }
}

/// Rendered rows at `width` run together, each trimmed of what frames it, so
/// whatever was wrapped across Rows reads whole.
fn run_together_at(application: &Application, width: u16) -> String {
    rendered_application_rows_at(application, width, 20)
        .iter()
        .map(|row| row.trim().trim_matches('│').trim())
        .collect()
}

/// The selected Remote lists the Relays it Serves through, each address
/// whole however narrow the overlay, and says how this Server stands at
/// each: logged in, needing a login, or holding no entry for it — one listed
/// with the Remote and never used.
#[test]
fn the_selected_remote_lists_its_relays_whole_saying_which_this_server_uses() {
    let company = "https://relay.company.example";
    let home = "https://relay.home.example";
    let elsewhere = "https://relay.elsewhere.example/through/a/path/long/enough/to/wrap";
    let relay = |address: &str, state: RelayState| Relay {
        address: address.to_owned(),
        state,
        unreachable: None,
        account: None,
        login: None,
        serve_through: false,
        login_needed_notice: None,
        pinned_in: None,
    };
    for width in [80, 48] {
        let mut application = super::support::access_application();
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::Relays(
                RelayListing {
                    instance: uuid::Uuid::from_u128(7),
                    revision: 1,
                    relays: vec![
                        relay(company, RelayState::LoggedIn),
                        relay(home, RelayState::LoginNeeded),
                    ],
                },
            )))
            .expect("take the pushed relays");
        open_connect(&mut application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
                edit_revision: Default::default(),
                name: "workstation".to_owned(),
                fingerprint: "workstation-fingerprint".to_owned(),
                ways: vec![
                    Way::Direct("10.0.0.8:7777".parse().unwrap()),
                    Way::Relay(company.to_owned()),
                    Way::Relay(home.to_owned()),
                    Way::Relay(elsewhere.to_owned()),
                ],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }]))
            .unwrap();
        application
            .handle_event(ApplicationEvent::RemoteProbed {
                name: "workstation".to_owned(),
                result: Ok(RemoteHealth {
                    protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                    status: RemoteStatus::Available,
                    unreachable: None,
                    wrong_pin: false,
                    host: None,
                }),
            })
            .unwrap();
        assert!(
            !run_together_at(&application, width).contains(company),
            "nothing is said of a remote's relays until it is chosen"
        );

        press(&mut application, KeyCode::Down);
        let picker = run_together_at(&application, width);
        for (address, standing) in [
            (company, "logged in"),
            (home, "login needed"),
            (elsewhere, "not added here, so not used"),
        ] {
            assert!(
                picker.contains(&format!("{address}{standing}"))
                    || picker.contains(&format!("{address} · {standing}")),
                "{address} is listed whole at {width} columns, saying it is {standing}: {picker}"
            );
        }
        let rows = rendered_application_rows_at(&application, width, 20);
        assert!(
            rows.iter()
                .any(|row| row.contains("workstation  Available")),
            "the remote stays in the list: {rows:?}"
        );
        assert!(
            width < 80
                || rows
                    .iter()
                    .any(|row| row.contains("https://relay.company.example · logged in")),
            "how this server stands at a relay is said beside it where that fits: {rows:?}"
        );
    }
}

#[test]
fn a_redemption_refused_says_all_of_why_however_narrow_the_overlay() {
    let refusal = "this server's account has reached the cap of 256 connections joined at once \
                   that the relay at https://relay.company.example sets for each account, so it \
                   joins no more until one ends; if that is too few, ask the relay's operator to \
                   raise the cap";
    for width in [80, 48] {
        let (mut application, request) = redemption_in_flight();
        application
            .handle_event(ApplicationEvent::InviteRedemptionFailed {
                request,
                error: refusal.to_owned(),

                identity_problem: None,
            })
            .unwrap();
        let details = prose_at(&application, width);
        assert!(details.contains("Configure remote"), "{details}");
        assert!(
            details.contains(refusal),
            "the refusal is wrapped whole at {width} columns: {details}"
        );
        assert!(
            width < 80 || details.contains("Enter pair · Esc cancel"),
            "{details}"
        );
    }
}

#[test]
fn pairing_another_remote_refuses_a_duplicate_prefilled_name_in_the_draft() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "known".to_owned(),
            ways: vec![Way::Direct("10.0.0.4:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();

    assert!(matches!(
        press(&mut application, KeyCode::Char('a')),
        ApplicationTransition::FindMachines(_)
    ));
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Paste invite")
    );
    application
        .handle_terminal_event(InputEvent::Paste("shaman-v1-another".to_owned()))
        .unwrap();
    let request = previewing(press(&mut application, KeyCode::Enter));
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-another".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: "new".to_owned(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                reaches_here: false,
            },
        })
        .unwrap();
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&application)
            .join(" ")
            .contains("different machine")
    );
    press(&mut application, KeyCode::Char('2'));
    prepare_after_confirm(&mut application, "studio2");
}

/// Confirm the previewed fingerprint, expect `PrepareInvite`, and deliver a
/// fresh reviewed preparation.
fn prepare_after_confirm(application: &mut Application, hostname: &str) {
    let ApplicationTransition::PrepareInvite { request, .. } = press(application, KeyCode::Enter)
    else {
        panic!("Enter prepares the invite after fingerprint confirmation");
    };
    application
        .handle_event(ApplicationEvent::InvitePrepared {
            request,
            prepared: PreparedInvite {
                hostname: hostname.to_owned(),
                fingerprint: "fingerprint".to_owned(),
                grant: PeerGrantPreset::Operate.grant().into(),
                serving_share: Some(true),
                supports_network_sharing_review: true,
                retained_identity: false,
                existing_local_share: None,
                initial_local_share: true,
            },
        })
        .unwrap();
}

/// The preview `transition` asks for.
fn previewing(transition: ApplicationTransition) -> ConnectRequest {
    match transition {
        ApplicationTransition::PreviewInvite { request, .. } => request,
        other => panic!("expected an invite previewed, got {other:?}"),
    }
}

/// The redemption `transition` asks for.
fn redemption(transition: ApplicationTransition) -> RedeemInviteRequest {
    match transition {
        ApplicationTransition::RedeemInvite { redemption, .. } => redemption,
        other => panic!("expected the invite redeemed, got {other:?}"),
    }
}

fn press_with(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("handle Connect overlay key")
}

/// Invite entry as `/pair` opens it, with the Remote listing it asks for in
/// the background already answered.
fn invite_entry() -> Application {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/pair");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .unwrap();
    application
}

/// The paired-Remote picker `/connect` opens, holding `studio` alone and
/// already probed.
fn studio_picker() -> Application {
    let mut application = super::support::access_application();
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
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
        .unwrap();
    application
}

fn confirm_studio(application: &mut Application) -> ServeRequest {
    let ApplicationTransition::Peers(PeerAsk::RemoveRemote { request_id, target }) =
        press(application, KeyCode::Char('x'))
    else {
        panic!("expected remote removal")
    };
    assert_eq!(target, (&studio_remote()).into());
    request_id
}
fn removal_in_flight() -> (Application, ServeRequest) {
    let mut application = studio_picker();
    press(&mut application, KeyCode::Down);
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue,
        "the first press only arms the removal"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("x confirm removal · any other key cancels")
    );
    let request_id = confirm_studio(&mut application);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Removing remote…")
    );
    (application, request_id)
}

/// A redemption asked for, and the request it was asked under.
fn redemption_in_flight() -> (Application, ConnectRequest) {
    let mut application = invite_entry();
    application
        .handle_terminal_event(InputEvent::Paste("shaman-v1-example".to_owned()))
        .unwrap();
    let request = previewing(press(&mut application, KeyCode::Enter));
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-example".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                reaches_here: false,
            },
        })
        .unwrap();
    prepare_after_confirm(&mut application, "studio");
    let ApplicationTransition::RedeemInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter pairs");
    };
    (application, request)
}

#[test]
fn pasted_invite_trims_surrounding_whitespace_and_preserves_interior_whitespace() {
    let mut application = invite_entry();
    application
        .handle_terminal_event(InputEvent::Paste(
            "  shaman-v2-EXAMPLE\nWRAPPED \n".to_owned(),
        ))
        .unwrap();

    let ApplicationTransition::PreviewInvite { invite, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter inspects the invite pasted");
    };
    assert_eq!(invite, "shaman-v2-EXAMPLE\nWRAPPED");
}

#[test]
fn every_invite_refusal_is_precise_and_visible_on_the_step_that_failed() {
    for (invite, error) in [
        (
            "not-an-invite",
            "Invite must start with `shaman-`; was all of it copied?",
        ),
        (
            "shaman-v2-e30",
            "That invite is from a newer Shaman; update Shaman here",
        ),
    ] {
        let mut application = invite_entry();
        application
            .handle_terminal_event(InputEvent::Paste(invite.to_owned()))
            .unwrap();
        let request = previewing(press(&mut application, KeyCode::Enter));
        application
            .handle_event(ApplicationEvent::InvitePreviewFailed {
                request,
                invite: invite.into(),
                error: error.to_owned(),
            })
            .unwrap();
        assert!(
            rendered_application_rows(&application)
                .join("\n")
                .contains(error)
        );
    }

    for error in ["Invite has expired", "Invite has already been spent"] {
        let (mut application, request) = redemption_in_flight();
        application
            .handle_event(ApplicationEvent::InviteRedemptionFailed {
                request,
                error: error.to_owned(),

                identity_problem: None,
            })
            .unwrap();
        let details = rendered_application_rows(&application).join("\n");
        assert!(details.contains("Configure remote"));
        assert!(details.contains(error));
    }
}

#[test]
fn successful_redemption_opens_the_paired_remote_picker() {
    let (mut application, request) = redemption_in_flight();
    application
        .handle_event(ApplicationEvent::RemoteRedeemed {
            request,
            remote: Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        })
        .unwrap();

    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("Begin on"));
    assert!(picker.contains("studio  Available"));
}

#[test]
fn pairing_another_remote_keeps_every_paired_remote_in_the_picker() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "studio-fingerprint".to_owned(),
            ways: vec![Way::Direct("10.0.0.4:7777".parse().unwrap())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .unwrap();
    press(&mut application, KeyCode::Char('a'));
    application
        .handle_terminal_event(InputEvent::Paste("shaman-v1-another".to_owned()))
        .unwrap();
    let request = previewing(press(&mut application, KeyCode::Enter));
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-another".to_owned().into(),
            preview: InvitePreview {
                hostname: "laptop".to_owned(),
                fingerprint: "laptop-fingerprint".to_owned(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                reaches_here: false,
            },
        })
        .unwrap();
    prepare_after_confirm(&mut application, "laptop");
    let ApplicationTransition::RedeemInvite { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter pairs");
    };
    application
        .handle_event(ApplicationEvent::RemoteRedeemed {
            request,
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: "laptop-fingerprint".to_owned(),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
        })
        .unwrap();

    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("studio  Available"));
    assert!(picker.contains("laptop  Available"));
}

#[test]
fn pasted_invite_shows_its_fingerprint_before_pairing_can_advance() {
    let mut application = invite_entry();

    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Paste("shaman-v1-example".to_owned()))
            .expect("paste invite"),
        ApplicationTransition::Continue
    );
    let ApplicationTransition::PreviewInvite { request, invite } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter inspects the invite pasted");
    };
    assert_eq!(invite, "shaman-v1-example");
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-example".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: "0123456789abcdef".repeat(4),
                ways: vec![Way::Direct("10.0.0.8:7777".parse().unwrap())],
                reaches_here: false,
            },
        })
        .expect("show invite fingerprint");

    let confirmation = rendered_application_rows(&application).join("\n");
    assert!(confirmation.contains("Confirm serving server"));
    assert!(confirmation.contains(&"0123456789abcdef".repeat(4)));
    assert!(confirmation.contains("Enter verify"));
    assert!(!confirmation.contains("Remote name"));

    prepare_after_confirm(&mut application, "studio");
    let details = rendered_application_rows(&application).join("\n");
    assert!(details.contains("Remote name"));
    assert!(details.contains("studio"));
}

#[test]
fn remote_name_is_editable_and_ways_are_redeemed_in_the_visible_priority_order() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/connect");
    press(&mut application, KeyCode::Enter);
    application
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .unwrap();
    press(&mut application, KeyCode::Char('a'));
    application
        .handle_terminal_event(InputEvent::Paste("shaman-v1-example".to_owned()))
        .unwrap();
    let request = previewing(press(&mut application, KeyCode::Enter));
    let first = Way::Direct("10.0.0.8:7777".parse().unwrap());
    let preferred = Way::Direct("192.168.1.24:7777".parse().unwrap());
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-example".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                ways: vec![first.clone(), preferred.clone()],
                reaches_here: false,
            },
        })
        .unwrap();
    prepare_after_confirm(&mut application, "studio");

    for _ in 0.."studio".len() {
        press(&mut application, KeyCode::Backspace);
    }
    for character in "desktop".chars() {
        press(&mut application, KeyCode::Char(character));
    }
    press(&mut application, KeyCode::Tab);
    press(&mut application, KeyCode::Down);
    press_with(&mut application, KeyCode::Up, KeyModifiers::SHIFT);

    let draft = rendered_application_rows(&application).join("\n");
    assert!(draft.contains("> desktop"));
    assert!(draft.contains("1. 192.168.1.24:7777"));
    assert!(draft.contains("2. 10.0.0.8:7777"));
    assert_eq!(
        redemption(press(&mut application, KeyCode::Enter)),
        RedeemInviteRequest {
            invite: "shaman-v1-example".into(),
            name: Some("desktop".to_owned()),
            ways: vec![preferred, first],
            pair_back: false,
            network_sharing: Some(true),
            network_sharing_reviewed: true,
            acked_serving_share: Some(true),
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        }
    );
}

#[test]
fn connect_is_semantic_and_an_empty_remote_listing_still_opens_the_picker() {
    let mut application = super::support::access_application();

    type_terminal_text(&mut application, "/connect");
    let completion = rendered_application_rows(&application).join("\n");
    assert!(completion.contains("/connect"));
    assert!(completion.contains("Begin on machine"));
    assert_eq!(SemanticCommandId::ConnectOpen.as_str(), "connect.open");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginConnecting
    );

    application
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .expect("open the remote picker for an empty remote listing");

    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("Begin on"), "{picker}");
    assert!(picker.contains("This machine"), "{picker}");
    assert!(!picker.contains("Paste invite"), "{picker}");
    assert!(picker.contains("a pair another"), "{picker}");
}

#[test]
fn an_empty_slash_lists_pairing_straight_after_choosing_a_remote() {
    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/");

    let palette = rendered_application_rows_at(&application, 100, 40);
    let connect = palette
        .iter()
        .position(|row| row.contains("/connect"))
        .unwrap_or_else(|| panic!("the empty palette offers /connect: {palette:#?}"));
    assert!(
        palette[connect + 1].contains("/pair"),
        "/pair stands immediately after /connect: {palette:#?}"
    );
}

#[test]
fn pair_opens_invite_entry_without_waiting_for_the_remote_listing() {
    let mut application = super::support::access_application();

    type_terminal_text(&mut application, "/pair");
    let completion = rendered_application_rows(&application).join("\n");
    assert!(completion.contains("/pair"), "{completion}");
    assert!(completion.contains("Pair with a remote"), "{completion}");
    assert_eq!(SemanticCommandId::PairOpen.as_str(), "pair.open");
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::BeginPairing(_)
    ));

    let entry = rendered_application_rows(&application).join("\n");
    assert!(entry.contains("Paste invite"), "{entry}");
    assert!(entry.contains("Enter inspect"), "{entry}");

    // The listing lands behind the Invite entry, for the duplicate-name
    // refusal and so a successful redemption has a picker to land on.
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .expect("take the background remote listing");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Paste invite")
    );
    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Paste invite")
    );
}

#[test]
fn removing_a_remote_takes_two_presses_and_says_the_remote_answered() {
    let (mut application, request_id) = removal_in_flight();
    assert_eq!(
        SemanticCommandId::ConnectRemoveRemote.as_str(),
        "connect.remove"
    );

    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
            request_id,
            result: Ok(RemoteRemoval {
                name: "studio".to_owned(),
                acknowledged: true,
            }),
        }))
        .expect("settle the removal");

    hear_remotes(&mut application, vec![]);
    let settled = rendered_application_rows(&application).join("\n");
    assert!(settled.contains("Begin on"), "{settled}");
    assert!(!settled.contains("studio  Available"), "{settled}");
    assert!(settled.contains("Removed studio"), "{settled}");

    press(&mut application, KeyCode::Down);
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Removed studio")
    );
}

#[test]
fn a_remote_that_does_not_answer_its_removal_is_forgotten_here_all_the_same() {
    let (mut application, request_id) = removal_in_flight();

    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
            request_id,
            result: Ok(RemoteRemoval {
                name: "studio".to_owned(),
                acknowledged: false,
            }),
        }))
        .expect("settle the unanswered removal");

    hear_remotes(&mut application, vec![]);
    let settled = rendered_application_rows(&application).join("\n");
    assert!(!settled.contains("studio  Available"), "{settled}");
    assert!(
        settled.contains("Removed studio from this machine."),
        "{settled}"
    );
}

#[test]
fn a_refused_removal_keeps_the_remote_listed_with_its_error_on_show() {
    let (mut application, request_id) = removal_in_flight();

    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
            request_id,
            result: Err("Server refused the removal".to_owned()),
        }))
        .expect("settle the refused removal");

    let settled = rendered_application_rows(&application).join("\n");
    assert!(settled.contains("studio  Available"), "{settled}");
    assert!(settled.contains("Server refused the removal"), "{settled}");
}

#[test]
fn moving_the_selection_disarms_a_removal_and_local_can_never_be_removed() {
    let mut application = studio_picker();
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char('x'));
    press(&mut application, KeyCode::Up);
    let disarmed = rendered_application_rows(&application).join("\n");
    assert!(
        !disarmed.contains("x confirm removal"),
        "moving the selection cancels the armed removal: {disarmed}"
    );

    // The keys are on Local now, which no press can remove.
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("x confirm removal")
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("studio  Available")
    );

    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char('x'));
    assert_eq!(
        press(&mut application, KeyCode::Char('z')),
        ApplicationTransition::Continue
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("x confirm removal"),
        "any other key cancels an armed removal"
    );
}

#[test]
fn removing_the_remote_the_landing_stands_on_turns_back_to_local() {
    let mut application = application_looking_at_studio();
    hear_remotes(&mut application, vec![studio_remote()]);
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
    assert_eq!(
        press(&mut application, KeyCode::Char('x')),
        ApplicationTransition::Continue
    );
    let request_id = confirm_studio(&mut application);

    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
            request_id,
            result: Ok(RemoteRemoval {
                name: "studio".into(),
                acknowledged: true,
            }),
        }))
        .unwrap();
    assert!(matches!(
        hear_remotes(&mut application, vec![]),
        ApplicationTransition::MoveLanding {
            origin: Origin::Local,
            ..
        }
    ));
    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    let landing = rendered_application_rows(&application).join("\n");
    assert!(
        landing.contains("studio was removed from this machine"),
        "removing the current Remote says so on this machine's Landing: {landing}"
    );
    assert!(!landing.contains("studio ·"), "{landing}");
}

/// Removing the Remote the Landing stands on from `/connect` always returns to
/// this machine's Landing showing "<name> was removed from this machine",
/// whether the TUI's own removal response lands before or after the Server's
/// pushed Remotes listing.
#[test]
fn removing_the_current_remote_shows_removal_words_regardless_of_arrival_order() {
    for push_first in [false, true] {
        let mut application = application_looking_at_studio();
        hear_remotes(&mut application, vec![studio_remote()]);
        open_connect(&mut application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
            .unwrap();
        assert_eq!(
            press(&mut application, KeyCode::Char('x')),
            ApplicationTransition::Continue
        );
        let request_id = confirm_studio(&mut application);

        let removal_event = || {
            ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
                request_id,
                result: Ok(RemoteRemoval {
                    name: "studio".into(),
                    acknowledged: true,
                }),
            })
        };
        if !push_first {
            assert_eq!(
                application.handle_event(removal_event()).unwrap(),
                ApplicationTransition::Continue
            );
        }
        assert!(matches!(
            hear_remotes(&mut application, vec![]),
            ApplicationTransition::MoveLanding {
                origin: Origin::Local,
                ..
            }
        ));
        if push_first {
            assert_eq!(
                application.handle_event(removal_event()).unwrap(),
                ApplicationTransition::Continue
            );
        }
        let picker = rendered_application_rows(&application).join("\n");
        assert!(
            picker.contains("Removed studio"),
            "push_first={push_first}: `/connect` settles with its note: {picker}"
        );
        assert_eq!(
            press(&mut application, KeyCode::Esc),
            ApplicationTransition::Continue
        );
        let landing = rendered_application_rows(&application).join("\n");
        assert!(
            landing.contains("studio was removed from this machine"),
            "push_first={push_first}: Landing says which Remote was removed: {landing}"
        );
        assert!(!landing.contains("studio ·"), "{landing}");
    }
}

#[test]
fn the_address_cursor_is_drawn_before_the_keys_reach_the_address_list() {
    let application = configure_remote_draft();

    let draft = rendered_application_rows(&application).join("\n");
    assert!(
        draft.contains("› 1. 10.0.0.8:7777"),
        "the row Shift+↑↓ would reorder is marked while the name field has the keys"
    );
    assert!(draft.contains("  2. 192.168.1.24:7777"));
    assert_eq!(
        connect_text_on(&application, PANDA.border).trim(),
        "› 1. 10.0.0.8:7777",
        "the address cursor is dimmed while the keys are in the name field"
    );
    assert_eq!(
        connect_text_on(&application, PANDA.primary).trim(),
        "> studio",
        "the name field is lit because it is where the keys are"
    );
}

#[test]
fn arrows_carry_the_keys_from_the_name_field_into_the_address_list() {
    let mut application = configure_remote_draft();

    press(&mut application, KeyCode::Down);
    assert_eq!(
        connect_text_on(&application, PANDA.primary).trim(),
        "› 1. 10.0.0.8:7777",
        "one Down press lights the address the cursor was already marking"
    );

    press_with(&mut application, KeyCode::Down, KeyModifiers::SHIFT);
    let reordered = rendered_application_rows(&application).join("\n");
    assert!(reordered.contains("  1. 192.168.1.24:7777"));
    assert!(reordered.contains("› 2. 10.0.0.8:7777"));
}

#[test]
fn arrows_wrap_between_the_address_list_and_the_name_field() {
    let mut application = configure_remote_draft();

    // The option to pair back stands between the end of the addresses and the
    // name field, so the column leads around through it.
    press(&mut application, KeyCode::Up);
    assert!(
        connect_text_on(&application, PANDA.primary)
            .trim()
            .starts_with("› [-] Also let studio"),
        "Up from the name field comes to the option at the foot of the column"
    );
    press(&mut application, KeyCode::Up);
    assert_eq!(
        connect_text_on(&application, PANDA.primary).trim(),
        "› 2. 192.168.1.24:7777",
        "and Up again enters the address list at its last row"
    );

    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char('!'));
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("> studio!"),
        "Down past the last address and the option hands the keys back to the name field"
    );

    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Up);
    press(&mut application, KeyCode::Char('?'));
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("> studio!?"),
        "Up from the first address hands the keys back to the name field"
    );
}

#[test]
fn the_priority_order_is_reorderable_before_the_keys_reach_the_address_list() {
    let mut application = configure_remote_draft();

    press_with(&mut application, KeyCode::Down, KeyModifiers::SHIFT);
    let reordered = rendered_application_rows(&application).join("\n");
    assert!(reordered.contains("  1. 192.168.1.24:7777"));
    assert!(
        reordered.contains("› 2. 10.0.0.8:7777"),
        "Shift+↓ moves the marked address without the reader entering the list first"
    );
    assert_eq!(
        connect_text_on(&application, PANDA.primary).trim(),
        "> studio",
        "reordering leaves the keys in the name field, so the name stays typeable"
    );

    press(&mut application, KeyCode::Char('!'));
    press_with(&mut application, KeyCode::Up, KeyModifiers::SHIFT);
    assert_eq!(
        redemption(press(&mut application, KeyCode::Enter)),
        RedeemInviteRequest {
            invite: "shaman-v1-example".into(),
            name: Some("studio!".to_owned()),
            ways: vec![
                Way::Direct("10.0.0.8:7777".parse().unwrap()),
                Way::Direct("192.168.1.24:7777".parse().unwrap())
            ],
            pair_back: false,
            network_sharing: Some(true),
            network_sharing_reviewed: true,
            acked_serving_share: Some(true),
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        }
    );
}

#[test]
fn the_configure_remote_screen_teaches_the_keys_it_answers() {
    let hint = rendered_application_rows(&configure_remote_draft()).join("\n");

    assert!(hint.contains("↑↓ move · Shift+↑↓ reorder · Tab field · Enter pair · Esc cancel"));
}

/// A Connect draft holding the Invite's two ways, with the keys where the
/// overlay leaves them: in the Remote name field.
fn configure_remote_draft() -> Application {
    let mut application = invite_entry();
    application
        .handle_terminal_event(InputEvent::Paste("shaman-v1-example".to_owned()))
        .unwrap();
    let request = previewing(press(&mut application, KeyCode::Enter));
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite: "shaman-v1-example".to_owned().into(),
            preview: InvitePreview {
                hostname: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                ways: vec![
                    Way::Direct("10.0.0.8:7777".parse().unwrap()),
                    Way::Direct("192.168.1.24:7777".parse().unwrap()),
                ],
                reaches_here: false,
            },
        })
        .unwrap();
    prepare_after_confirm(&mut application, "studio");
    application
}

/// The Connect overlay text this frame draws on `background`, read across the
/// whole terminal because the overlay is centred in it.
fn connect_text_on(application: &Application, background: Color) -> String {
    text_on(application, background, (80, 24), 0..80)
}

/// What the Client's own Server says of its Remotes, as any Client or
/// command changes them.
fn hear_remotes(application: &mut Application, remotes: Vec<Remote>) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Remotes(remotes)))
        .expect("take the Server's Remotes")
}

/// Another Client, or a command, removing the Remote the Landing stands on
/// closes the Session open there and moves the Landing to this machine, with the
/// draft, saying which Remote was removed.
#[test]
fn a_remote_removed_by_another_hand_under_the_landing_returns_to_the_landing_saying_so() {
    let mut application = application_looking_at_studio();
    hear_remotes(&mut application, vec![studio_remote()]);
    let session_id = SessionId::new();
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();
    type_terminal_text(&mut application, "words worth keeping");

    assert_eq!(
        hear_remotes(&mut application, Vec::new()),
        ApplicationTransition::MoveLanding {
            origin: Origin::Local,
            catalog_origins: HashSet::new(),
        }
    );
    let asked = application.take_asked_again();
    let [streams, stands] = asked.as_slice() else {
        panic!("the streams, and where the landing stands: {asked:?}");
    };
    assert_eq!(
        *streams,
        ApplicationTransition::ReconcileCatalogOrigins {
            catalog_origins: HashSet::new(),
            requests: Vec::new(),
        },
        "no stream is kept for the Remote removed"
    );
    assert!(
        matches!(
            stands,
            ApplicationTransition::ResolveWorkspace {
                origin: Origin::Local,
                surface: WorkspaceResolutionSurface::Landing,
                ..
            }
        ),
        "{stands:?}"
    );

    let landing = rendered_application_rows(&application).join("\n");
    assert!(
        landing.contains("studio was removed from this machine"),
        "{landing}"
    );
    assert!(landing.contains("words worth keeping"), "{landing}");
    assert!(!landing.contains("studio ·"), "{landing}");
}

/// A Remote renamed by another hand is followed under its new name: the Landing
/// and open Session stay in place under it — keeping typed draft text and any
/// Prompt on its way — with nothing said.
#[test]
fn a_remote_renamed_by_another_hand_under_the_landing_is_followed_under_its_new_name() {
    let mut application = application_looking_at_studio();
    hear_remotes(&mut application, vec![studio_remote()]);
    let session_id = SessionId::new();
    let studio_origin = Origin::Remote("studio".to_owned());
    let studio_ref = SessionReference::new(studio_origin, session_id);
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();

    // Submit a Prompt (leaving it in flight), then type a follow-up draft.
    type_terminal_text(&mut application, "prompt in flight");
    let ApplicationTransition::AdmitPrompt {
        session: asked_session,
        request,
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("expected AdmitPrompt for the submitted Prompt");
    };
    assert_eq!(asked_session, studio_ref);
    type_terminal_text(&mut application, "draft kept across rename");

    let mut desk = studio_remote();
    desk.name = "desk".to_owned();
    let desk_origin = Origin::Remote("desk".to_owned());

    assert_eq!(
        hear_remotes(&mut application, vec![desk]),
        ApplicationTransition::FollowRenamedSession {
            session: SessionReference::new(desk_origin.clone(), session_id),
            catalog_origins: HashSet::from([desk_origin.clone()]),
        }
    );
    // Even before the fresh subscription delivers its snapshot, the open
    // Session, new name, and typed draft remain intact in place.
    let immediate = rendered_application_rows(&application).join("\n");
    assert!(
        immediate.contains("desk ·"),
        "the new name stands where the old did immediately: {immediate}"
    );
    assert!(
        immediate.contains("draft kept across rename"),
        "typed draft text survives the rename: {immediate}"
    );
    assert!(!immediate.contains("studio"), "{immediate}");

    // The re-established live subscription delivers a fresh snapshot carrying
    // the Prompt admitted on the Remote, and the admission response stamped
    // with the pre-rename reference still settles it.
    let mut after_rename = navigable_session_snapshot(session_id, std::path::Path::new("."), 1);
    after_rename.prompts.push(shaman::protocol::Prompt {
        id: request.prompt.id,
        text: request.prompt.text.clone(),
        author: None,
        delivery: request.delivery,
        status: shaman::protocol::PromptStatus::Pending,
        admission_order: shaman::protocol::PromptOrder(1),
        withdrawal: None,
        taken: None,
        refused_in: None,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    });
    application
        .handle_event(ApplicationEvent::PromptAdmissionSucceeded {
            session: studio_ref,
            prompt_id: request.prompt.id,
        })
        .expect("admission stamped with the old Remote name settles");
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(after_rename),
        ))
        .expect("the Session's re-established subscription delivers under the new name");
    let shown = rendered_application_rows(&application).join("\n");
    assert!(
        shown.contains("desk ·"),
        "the new name stands where the old did: {shown}"
    );
    assert!(
        shown.contains("draft kept across rename"),
        "the typed draft survives the fresh attach too: {shown}"
    );
    assert!(!shown.contains("studio"), "{shown}");
    assert!(!shown.contains("removed"), "{shown}");

    // Submitting the preserved draft targets the renamed Remote.
    let ApplicationTransition::AdmitPrompt {
        session: next_session,
        request: next_request,
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("expected AdmitPrompt on the renamed Remote");
    };
    assert_eq!(next_session, SessionReference::new(desk_origin, session_id));
    assert_eq!(next_request.prompt.text, "draft kept across rename");
}

/// Renaming an Unreachable Remote while a hydrated Session is open on it
/// re-establishes a retrying subscription (`FollowRenamedSession`) rather than
/// a one-shot attach, keeps the Unreachable presentation under the new name,
/// and resumes live updates once the Remote recovers.
#[test]
fn renaming_an_unreachable_remote_keeps_a_retrying_subscription_that_recovers() {
    let mut application = application_looking_at_studio();
    hear_remotes(&mut application, vec![studio_remote()]);
    let session_id = SessionId::new();
    let studio_origin = Origin::Remote("studio".to_owned());
    application
        .handle_event(ApplicationEvent::SessionAttached(
            navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
        ))
        .unwrap();

    // The Remote becomes Unreachable before the rename.
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: studio_origin.clone(),
            event: ManagedEvent::Recovering(shaman::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_millis(250),
                unreachable: None,
            }),
        })
        .unwrap();
    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(studio_origin))
        .unwrap();
    let unreachable_before = rendered_application_rows(&application).join("\n");
    assert!(
        unreachable_before.contains("studio"),
        "Unreachable state names the Remote: {unreachable_before}"
    );

    // Rename `studio` -> `desk` while Unreachable: emits `FollowRenamedSession`
    // (which spawns a retrying `RuntimeRequest::Subscribe` instead of a
    // one-shot `ViewAndAttach`).
    let mut desk = studio_remote();
    desk.name = "desk".to_owned();
    let desk_origin = Origin::Remote("desk".to_owned());
    assert_eq!(
        hear_remotes(&mut application, vec![desk]),
        ApplicationTransition::FollowRenamedSession {
            session: SessionReference::new(desk_origin.clone(), session_id),
            catalog_origins: HashSet::from([desk_origin.clone()]),
        }
    );
    let unreachable_after = rendered_application_rows(&application).join("\n");
    assert!(
        unreachable_after.contains("desk"),
        "Unreachable banner follows under the renamed Remote: {unreachable_after}"
    );
    assert!(!unreachable_after.contains("studio"), "{unreachable_after}");

    // When `desk` recovers, the catalog clears Unreachable and the retrying
    // subscription delivers a fresh snapshot seamlessly.
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: desk_origin,
            event: ManagedEvent::RemoteRecovered,
        })
        .unwrap();
    let mut recovered_snapshot =
        navigable_session_snapshot(session_id, std::path::Path::new("."), 2);
    recovered_snapshot.title = "Recovered after rename".to_owned();
    application
        .handle_event(ApplicationEvent::Session(
            shaman::managed_client::SessionEvent::snapshot(recovered_snapshot),
        ))
        .unwrap();
    let recovered = rendered_application_rows(&application).join("\n");
    assert!(
        recovered.contains("Recovered after rename"),
        "live snapshot lands under the renamed Remote after recovery: {recovered}"
    );
    assert!(recovered.contains("desk ·"), "{recovered}");
    assert!(
        !recovered.contains("unreachable") && !recovered.contains("Reconnecting"),
        "recovery clears the Unreachable banner: {recovered}"
    );
}

/// An open `/connect` overlay refreshes in place when the Server pushes a
/// changed Remotes listing, so a renamed or removed row never strands the
/// Landing and a newly paired Remote appears immediately.
#[test]
fn an_open_connect_overlay_refreshes_when_remotes_change() {
    let mut application = super::support::access_application();
    hear_remotes(&mut application, vec![studio_remote()]);
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![studio_remote()]))
        .unwrap();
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
        .unwrap();
    // Move selection onto `studio`.
    assert_eq!(
        press(&mut application, KeyCode::Down),
        ApplicationTransition::Continue
    );

    // Rename `studio` -> `desk` and pair `laptop` while `/connect` is open.
    let mut desk = studio_remote();
    desk.name = "desk".to_owned();
    let laptop = Remote {
        edit_revision: Default::default(),
        name: "laptop".to_owned(),
        fingerprint: "laptop-fp".to_owned(),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    hear_remotes(&mut application, vec![desk.clone(), laptop.clone()]);
    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("desk"), "renamed Remote shows: {picker}");
    assert!(picker.contains("laptop"), "gained Remote shows: {picker}");
    assert!(
        !picker.contains("studio"),
        "stale name leaves `/connect`: {picker}"
    );

    // Selection followed the renamed Remote by fingerprint; Enter turns to `desk`.
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::MoveLanding {
            origin: Origin::Remote("desk".to_owned()),
            catalog_origins: HashSet::from([
                Origin::Remote("desk".to_owned()),
                Origin::Remote("laptop".to_owned()),
            ]),
        }
    );

    // Reopen `/connect` and remove `desk` while open: its row leaves.
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![desk, laptop.clone()]))
        .unwrap();
    hear_remotes(&mut application, vec![laptop]);
    let after_removal = rendered_application_rows(&application).join("\n");
    assert!(
        !after_removal.contains("desk"),
        "removed Remote leaves `/connect`: {after_removal}"
    );
    assert!(after_removal.contains("laptop"), "{after_removal}");
}

/// A Remote the Landing does not stand on goes with nothing said.
#[test]
fn a_remote_removed_by_another_hand_elsewhere_says_nothing() {
    let mut application = super::support::access_application();
    hear_remotes(&mut application, vec![studio_remote()]);

    assert_eq!(
        hear_remotes(&mut application, Vec::new()),
        ApplicationTransition::ReconcileCatalogOrigins {
            catalog_origins: HashSet::new(),
            requests: Vec::new(),
        }
    );
    let landing = rendered_application_rows(&application).join("\n");
    assert!(!landing.contains("removed"), "{landing}");
}

/// Coalesced `remove("studio", fp-1) + rename("laptop" -> "studio", fp-2)` in
/// one pushed `ManagedEvent::Remotes` handles both Landing positions cleanly:
/// - Landing on `"laptop"` stays on fp-2 under `"studio"` with its open
///   Session, typed draft, and `/connect` probe status intact;
/// - Landing on `"studio"` returns to Local Landing saying `"studio was removed
///   from this machine"`, while fp-2 survives under `"studio"`.
#[test]
fn coalesced_remove_and_rename_onto_the_removed_name_keeps_the_surviving_remote_intact() {
    let remote = |name: &str, fp: &str| Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: fp.to_owned(),
        ways: Vec::new(),
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };

    // Case 1: Landing on `laptop` (fp-2) with an open hydrated Session + draft.
    {
        let mut application = super::support::access_application();
        let studio = remote("studio", "fp-1");
        let laptop = remote("laptop", "fp-2");
        hear_remotes(&mut application, vec![studio.clone(), laptop.clone()]);

        // Probe both in `/connect`: studio unreachable, laptop reachable.
        open_connect(&mut application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![studio, laptop]))
            .unwrap();
        application
            .handle_event(ApplicationEvent::RemoteProbed {
                name: "studio".to_owned(),
                result: Err("timed out".to_owned()),
            })
            .unwrap();
        application
            .handle_event(ApplicationEvent::RemoteProbed {
                name: "laptop".to_owned(),
                result: Ok(RemoteHealth {
                    protocol_version: Some(shaman::protocol::PROTOCOL_VERSION),
                    status: RemoteStatus::Available,
                    unreachable: None,
                    wrong_pin: false,
                    host: None,
                }),
            })
            .unwrap();
        // Select laptop (row 2: 0=local, 1=studio, 2=laptop) and move the landing there.
        press(&mut application, KeyCode::Down);
        press(&mut application, KeyCode::Down);
        press(&mut application, KeyCode::Enter);

        let studio_origin = Origin::Remote("studio".to_owned());
        let session_id = SessionId::new();
        application
            .handle_event(ApplicationEvent::SessionAttached(
                navigable_session_snapshot(session_id, std::path::Path::new("."), 1),
            ))
            .unwrap();
        for ch in "keep my laptop draft".chars() {
            press(&mut application, KeyCode::Char(ch));
        }

        let transition = hear_remotes(&mut application, vec![remote("studio", "fp-2")]);
        assert_eq!(
            transition,
            ApplicationTransition::FollowRenamedSession {
                catalog_origins: HashSet::from([studio_origin.clone()]),
                session: SessionReference::new(studio_origin, session_id),
            },
            "Landing on laptop follows fp-2 onto studio instead of being wiped by studio's removal"
        );
        let screen = rendered_application_rows(&application).join("\n");
        assert!(screen.contains("keep my laptop draft"), "{screen}");
        assert!(
            !screen.contains("was removed from this machine"),
            "{screen}"
        );

        // `/connect` kept laptop's reachable probe status under its new name `studio`,
        // rather than dead fp-1's unreachable status.
        open_connect(&mut application);
        let picker = rendered_application_rows(&application).join("\n");
        assert!(picker.contains("studio"), "{picker}");
        assert!(!picker.contains("unreachable"), "{picker}");
    }

    // Case 2: Landing on `studio` (fp-1) while `studio` (fp-1) is removed and
    // `laptop` (fp-2) takes the name `studio`.
    {
        let mut application = super::support::access_application();
        let studio = remote("studio", "fp-1");
        let laptop = remote("laptop", "fp-2");
        hear_remotes(&mut application, vec![studio.clone(), laptop.clone()]);
        open_connect(&mut application);
        application
            .handle_event(ApplicationEvent::RemotesListed(vec![studio, laptop]))
            .unwrap();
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
            .unwrap();
        // Turn toward `studio` (row 1).
        press(&mut application, KeyCode::Down);
        assert_eq!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::MoveLanding {
                origin: Origin::Remote("studio".to_owned()),
                catalog_origins: HashSet::from([
                    Origin::Remote("studio".to_owned()),
                    Origin::Remote("laptop".to_owned())
                ]),
            }
        );

        let transition = hear_remotes(&mut application, vec![remote("studio", "fp-2")]);
        assert_eq!(
            transition,
            ApplicationTransition::MoveLanding {
                origin: Origin::Local,
                catalog_origins: HashSet::from([Origin::Remote("studio".to_owned())]),
            },
            "Landing on removed studio returns to Local Landing"
        );
        let landing = rendered_application_rows(&application).join("\n");
        assert!(
            landing.contains("studio was removed from this machine"),
            "{landing}"
        );
    }
}

/// Pasting a v2 invite (with surrounding whitespace only) into `/pair` submits
/// the exact string for preview, displays the complete 64-hex pin and ways from
/// `shaman_pairing::invite_v2`, rejects interior whitespace and >32 KiB pastes
/// without silent truncation, and surfaces v1 vs future update guidance cleanly.
#[test]
fn pair_paste_and_preview_show_full_v2_pin_and_update_guidance() {
    use crate::support::qr_code::SYNTHETIC_V2_LAN_RELAY;
    use shaman_pairing::invite_v2::{
        NEWER_INVITE_VERSION_MESSAGE, OLD_INVITE_MESSAGE, preview_invite_v2,
    };

    let mut application = super::support::access_application();
    type_terminal_text(&mut application, "/pair");
    press(&mut application, KeyCode::Enter);

    // Surrounding whitespace is trimmed on user input; interior whitespace is
    // preserved so corrupted v2 pastes are rejected by the codec.
    let pasted = format!("  {SYNTHETIC_V2_LAN_RELAY}\r\n  ");
    application
        .handle_terminal_event(InputEvent::Paste(pasted))
        .expect("paste v2 invite");
    let ApplicationTransition::PreviewInvite { request, invite } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter submits pasted v2 invite for preview");
    };
    assert_eq!(invite.0, SYNTHETIC_V2_LAN_RELAY);

    // Verify interior whitespace in a v2 paste is NOT silently stripped.
    let mut interior_ws_app = super::support::access_application();
    type_terminal_text(&mut interior_ws_app, "/pair");
    press(&mut interior_ws_app, KeyCode::Enter);
    let with_interior_space = format!(
        "{} {}",
        &SYNTHETIC_V2_LAN_RELAY[..80],
        &SYNTHETIC_V2_LAN_RELAY[80..]
    );
    interior_ws_app
        .handle_terminal_event(InputEvent::Paste(with_interior_space.clone()))
        .expect("paste v2 invite with interior space");
    let ApplicationTransition::PreviewInvite {
        invite: submitted, ..
    } = press(&mut interior_ws_app, KeyCode::Enter)
    else {
        panic!("Enter submits invite for preview");
    };
    assert_eq!(submitted.0, with_interior_space);
    assert!(preview_invite_v2(&submitted.0, false).is_err());

    let preview = preview_invite_v2(&invite.0, false).expect("valid v2 synthetic invite");
    assert_eq!(preview.fingerprint.len(), 64);
    application
        .handle_event(ApplicationEvent::InvitePreviewed {
            request,
            invite,
            preview: preview.clone(),
        })
        .expect("display v2 preview");

    let rendered = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(rendered.contains(&preview.fingerprint), "{rendered}");
    assert!(rendered.contains("192.168.1.20:7777"), "{rendered}");
    assert!(rendered.contains("https://relay.example.com"), "{rendered}");

    // Oversize paste (>32 KiB) is rejected locally without silent truncation.
    let mut oversize_app = super::support::access_application();
    type_terminal_text(&mut oversize_app, "/pair");
    press(&mut oversize_app, KeyCode::Enter);
    oversize_app
        .handle_terminal_event(InputEvent::Paste(format!(
            "shaman-v2-{}",
            "A".repeat(40_000)
        )))
        .expect("paste oversize invite");
    assert_eq!(
        press(&mut oversize_app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let err_rendered = rendered_application_rows_at(&oversize_app, 80, 24).join(" ");
    assert!(
        err_rendered.contains("32 KiB"),
        "oversize paste must report the 32 KiB ceiling: {err_rendered}"
    );

    // v1 and future errors returned by the v2 codec render verbatim.
    for (sample, expected) in [
        ("shaman-v1-eyJ3IjpbXX0", OLD_INVITE_MESSAGE),
        ("shaman-v3-AAAA", NEWER_INVITE_VERSION_MESSAGE),
    ] {
        let mut app = super::support::access_application();
        type_terminal_text(&mut app, "/pair");
        press(&mut app, KeyCode::Enter);
        app.handle_terminal_event(InputEvent::Paste(sample.to_owned()))
            .expect("paste invite");
        let ApplicationTransition::PreviewInvite { request, invite } =
            press(&mut app, KeyCode::Enter)
        else {
            panic!("Enter previews {sample}");
        };
        let err = preview_invite_v2(&invite.0, false).unwrap_err();
        assert_eq!(err.message(), expected);
        app.handle_event(ApplicationEvent::InvitePreviewFailed {
            request,
            invite,
            error: err.message().to_owned(),
        })
        .expect("show preview error");
        let prose = rendered_application_rows_at(&app, 80, 24)
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(prose.contains(expected), "{sample}: {prose}");
    }
}

#[test]
fn connect_passive_details_show_paused_access_discovery_ways_and_coalesced_check() {
    let mut application = super::support::access_application();
    open_connect(&mut application);
    application
        .handle_event(ApplicationEvent::RemotesListed(vec![Remote {
            edit_revision: Default::default(),
            name: "studio".to_owned(),
            fingerprint: "a".repeat(64),
            ways: vec![
                Way::Direct("192.168.1.20:7443".parse().unwrap()),
                Way::Relay("https://relay.example.com".to_owned()),
            ],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: Some(Vec::new()),
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        }]))
        .expect("list remotes");

    // Select studio and open details (`v`): strictly passive, shows connection,
    // paused access separately with remedy, LAN discovery state, and ways,
    // with zero UDP claims and zero discovery material.
    press(&mut application, KeyCode::Down);
    assert_eq!(
        press(&mut application, KeyCode::Char('v')),
        ApplicationTransition::Continue
    );
    let details = rendered_application_rows_at(&application, 100, 30).join("\n");
    assert!(details.contains("Connection: Available"), "{details}");
    assert!(details.contains("Access: Access paused"), "{details}");
    assert!(
        details.contains("Access is paused on that server. Ask its owner to resume access there."),
        "{details}"
    );
    assert!(
        details.contains("LAN discovery: looking for paired servers on the local network"),
        "live browsing state must not show staged-off text: {details}"
    );
    assert!(!details.contains("not active yet"), "{details}");
    assert!(details.contains("192.168.1.20:7443"), "{details}");
    assert!(details.contains("https://relay.example.com"), "{details}");
    assert!(details.contains("c check connectivity"), "{details}");
    assert!(!details.to_lowercase().contains("udp"), "{details}");
    assert!(
        !details.to_lowercase().contains("discovery_secret"),
        "{details}"
    );

    // Explicit `c` checks connectivity; second press while checking coalesces.
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CheckRemoteConnectivity("studio".to_owned(), 1)
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::Continue
    );
    let checking = rendered_application_rows_at(&application, 100, 30).join("\n");
    assert!(checking.contains("Checking connectivity…"), "{checking}");

    // Typed wrong-pin answer surfaces attempt-scoped identity mismatch guidance
    // in both details and list view without ever claiming the pairing is revoked.
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: None,
                wrong_pin: true,
                host: None,
            }),
        })
        .expect("apply wrong-pin connectivity check result");
    let wrong_pin_details = rendered_application_rows_at(&application, 120, 30)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        wrong_pin_details.contains("Unavailable · wrong server identity"),
        "{wrong_pin_details}"
    );
    assert!(
        wrong_pin_details.contains("Wrong server identity on this attempt"),
        "{wrong_pin_details}"
    );
    assert!(
        !wrong_pin_details.to_ascii_lowercase().contains("revoked"),
        "{wrong_pin_details}"
    );

    // Arrival order B: server pushes `Remotes` with `status: Unavailable` AFTER
    // the check response — wrong-pin guidance MUST stay preserved.
    let mut unavailable_studio = Remote {
        edit_revision: Default::default(),
        name: "studio".to_owned(),
        fingerprint: "a".repeat(64),
        ways: vec![
            Way::Direct("192.168.1.20:7443".parse().unwrap()),
            Way::Relay("https://relay.example.com".to_owned()),
        ],
        status: RemoteStatus::Unavailable,
        icon: None,
        capabilities: Some(Vec::new()),
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    hear_remotes(&mut application, vec![unavailable_studio.clone()]);
    let after_unavailable_push = rendered_application_rows_at(&application, 120, 30)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        after_unavailable_push.contains("Wrong server identity on this attempt"),
        "Remotes Unavailable update after check response must not wipe wrong-pin guidance: {after_unavailable_push}"
    );

    // Recovery: a subsequent `Remotes` update with `status: Available` clears
    // prior wrong-pin guidance.
    unavailable_studio.status = RemoteStatus::Available;
    hear_remotes(&mut application, vec![unavailable_studio.clone()]);
    let after_recovery = rendered_application_rows_at(&application, 120, 30)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        !after_recovery.contains("Wrong server identity on this attempt"),
        "transition back to Available must clear stale wrong-pin guidance: {after_recovery}"
    );

    // Arrival order A: server pushes `Remotes` with `status: Unavailable` BEFORE
    // the check response — wrong-pin guidance renders cleanly when check lands.
    unavailable_studio.status = RemoteStatus::Unavailable;
    hear_remotes(&mut application, vec![unavailable_studio]);
    assert_eq!(
        press(&mut application, KeyCode::Char('c')),
        ApplicationTransition::CheckRemoteConnectivity("studio".to_owned(), 2)
    );
    application
        .handle_event(ApplicationEvent::RemoteProbed {
            name: "studio".to_owned(),
            result: Ok(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: None,
                wrong_pin: true,
                host: None,
            }),
        })
        .expect("apply order-A wrong-pin check result");
    let order_a_details = rendered_application_rows_at(&application, 120, 30)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        order_a_details.contains("Wrong server identity on this attempt"),
        "{order_a_details}"
    );
}

#[test]
fn verified_invite_copies_the_full_fingerprint_and_forgets_terms_on_reconnect() {
    let mut app = configure_remote_draft();
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Char('y')),
        ApplicationTransition::CopyToClipboard("fingerprint".to_string().into())
    );
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Connecting))
        .unwrap();
    assert!(
        !rendered_application_rows_at(&app, 100, 30)
            .join(" ")
            .contains("Network read: allowed")
    );
}
#[test]
fn tui_prepare_before_commit_reviews_sharing_and_cancel_preserves_invite() {
    let mut application = configure_remote_draft();
    let review = rendered_application_rows_at(&application, 100, 30)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(review.contains("Network read: allowed"), "{review}");
    assert!(review.contains("studio’s sharing choice: on"), "{review}");
    assert!(
        review.contains("[x] Share connection details (s to toggle)"),
        "{review}"
    );
    assert!(
        review.contains("Cancelling leaves the invite unspent"),
        "{review}"
    );

    // Move off the name field so `s` toggles local sharing, then cancel without committing.
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char('s'));
    let toggled = rendered_application_rows_at(&application, 100, 30)
        .join(" ")
        .replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        toggled.contains("[ ] Share connection details (s to toggle)"),
        "{toggled}"
    );

    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue,
        "Esc during review cancels without committing or spending the invite"
    );
}

#[test]
fn leader_opens_the_picker_over_a_populated_remote_composer() {
    let mut app = application_looking_at_studio();
    type_terminal_text(&mut app, "leave this here");
    press_with(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL);
    assert_eq!(
        press(&mut app, KeyCode::Char('s')),
        ApplicationTransition::BeginConnecting
    );
    press(&mut app, KeyCode::Esc);
    assert!(
        rendered_application_rows(&app)
            .join("\n")
            .contains("leave this here")
    );
}

#[test]
fn inline_invite_is_never_a_prompt_or_a_history_entry() {
    let mut app = super::support::access_application();
    type_terminal_text(&mut app, "/pair malformed-private-value");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        ApplicationTransition::Continue
    );
    let shown = rendered_application_rows(&app).join("\n");
    assert!(shown.contains("Paste again"), "{shown}");
    press(&mut app, KeyCode::Up);
    assert!(
        !rendered_application_rows(&app)
            .join("\n")
            .contains("malformed-private-value")
    );
}

#[test]
fn peers_and_serve_open_the_same_terminal_controls() {
    for slash in ["/peers", "/serve"] {
        let mut app = super::support::access_application();
        type_terminal_text(&mut app, slash);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            ApplicationTransition::Continue
        );
        let shown = rendered_application_rows(&app).join("\n");
        assert!(shown.contains("No peers paired yet"), "{slash}: {shown}");
    }
}

#[test]
fn a_collapsed_inline_invite_never_becomes_a_queued_prompt() {
    let mut app = super::support::access_application();
    let pasted = format!("/pair\n{}", "private-value\n".repeat(200));
    app.handle_terminal_event(InputEvent::Paste(pasted))
        .unwrap();
    assert_eq!(
        app.handle_event(ApplicationEvent::Command(CommandId::SubmitQueue))
            .unwrap(),
        ApplicationTransition::Continue
    );
    let shown = rendered_application_rows(&app).join("\n");
    assert!(shown.contains("Paste again"), "{shown}");
    assert!(!shown.contains("private-value"));
}

#[test]
fn a_late_withdrawal_answer_cannot_remove_a_new_machine_with_the_same_name() {
    let (mut application, request_id) = removal_in_flight();
    let mut replacement = studio_remote();
    replacement.fingerprint = "replacement".into();
    hear_remotes(&mut application, vec![replacement.clone()]);
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
            request_id,
            result: Ok(RemoteRemoval {
                name: "studio".into(),
                acknowledged: false,
            }),
        }))
        .unwrap();
    assert_eq!(
        application.client_model().remotes().listed(),
        &[replacement]
    );
    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("studio  Available"), "{picker}");
}

#[test]
fn a_withdrawal_after_closing_connect_still_reports_unconfirmed_cleanup() {
    let (mut application, request_id) = removal_in_flight();
    press(&mut application, KeyCode::Esc);
    hear_remotes(&mut application, vec![]);
    application
        .handle_event(ApplicationEvent::Peers(PeerAnswer::RemoteRemoved {
            request_id,
            result: Ok(RemoteRemoval {
                name: "studio".into(),
                acknowledged: false,
            }),
        }))
        .unwrap();
    let landing = rendered_application_rows(&application).join("\n");
    assert!(!landing.contains("Begin on"), "{landing}");
    assert!(landing.contains("may still allow"), "{landing}");
    assert!(
        application
            .client_model()
            .composer_line()
            .unwrap()
            .contains("delegated work")
    );
}

#[test]
fn inline_invite_reviews_all_ways_locally_and_restores_the_draft() {
    use shaman_pairing::invite_v2::{IdentityPin, InviteToken, InviteV2, encode_invite_v2};
    let invite = encode_invite_v2(&InviteV2 {
        serving_pin: IdentityPin::from_bytes([66; 32]),
        token: InviteToken::from_bytes([91; 32]),
        hostname: "studio".into(),
        ways: (1..=64)
            .map(|n| Way::Direct(format!("10.1.2.{n}:7777").parse().unwrap()))
            .collect(),
    })
    .unwrap();
    let mut app = super::support::access_application();
    type_terminal_text(&mut app, "unfinished");
    assert_eq!(
        app.handle_terminal_event(InputEvent::Paste(format!("/pair {}", invite.0)))
            .unwrap(),
        ApplicationTransition::Continue
    );
    let shown = rendered_application_rows(&app).join(" ");
    assert!(shown.contains("Unverified hostname: studio"), "{shown}");
    assert!(!shown.contains(&invite.0));
    for _ in 0..80 {
        press(&mut app, KeyCode::Down);
    }
    assert!(
        rendered_application_rows(&app)
            .join(" ")
            .contains("10.1.2.64:7777")
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.client_model().invite_review().is_none());
    assert!(
        rendered_application_rows(&app)
            .join(" ")
            .contains("unfinished")
    );
}

#[test]
fn invite_review_name_accepts_y_and_tab_returns_to_copy() {
    let mut app = super::support::access_application();
    let invite =
        shaman_pairing::invite_v2::encode_invite_v2(&shaman_pairing::invite_v2::InviteV2 {
            serving_pin: shaman_pairing::invite_v2::IdentityPin::from_bytes([42; 32]),
            token: shaman_pairing::invite_v2::InviteToken::from_bytes([15; 32]),
            hostname: "stud".into(),
            ways: vec![Way::Direct("10.0.0.1:7777".parse().unwrap())],
        })
        .unwrap();
    app.handle_terminal_event(InputEvent::Paste(invite.0))
        .unwrap();
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        press(&mut app, KeyCode::Char('y')),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(&app)
            .join(" ")
            .contains("Local name: study")
    );
    press(&mut app, KeyCode::Tab);
    assert!(matches!(
        press(&mut app, KeyCode::Char('y')),
        ApplicationTransition::CopyToClipboard(_)
    ));
}
