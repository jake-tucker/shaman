//! The session picker: ordering, search, scope, attach, and deletion.

use crate::tui_rendering::support::{
    PANDA, connected_application, connected_application_homed, enter_active_session,
    failed_session_snapshot, left_click_at, named_workspace_path, navigable_session_snapshot,
    noncanonical_spelling, point_at, rendered_application_buffer, rendered_application_rows,
    rendered_application_rows_at, rendered_row, text_position, type_terminal_text, workspace_dir,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        EffectiveSettings, ModelAvailability, Origin, PromptId, Remote, RemoteStatus, Session,
        SessionCatalogRevision, SessionCatalogSnapshot, SessionCreated, SessionDeleted, SessionId,
        SessionListItem, SessionStatus, SessionSummary, SessionTimestamp, SessionTitleChanged,
        SettingsSnapshot, SidebarSettings, SidebarVisibility, UnreadableSessionSummary, Workspace,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SessionListRequest,
        SessionListScope, SessionListSurface,
    },
};

#[test]
fn sessions_command_opens_a_loading_picker_for_the_current_workspace() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    type_terminal_text(&mut application, "/sessions");

    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("/sessions")
    );
    expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("select /sessions"),
        SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into()),
    );

    let picker = rendered_application_rows(&application).join("\n");
    assert!(picker.contains("Sessions"));
    assert!(picker.contains("Loading"));
}

/// The server canonicalizes the Workspace it narrows a listing by, so a
/// client asking for "where I am" has to ask in the same reading — a launch
/// spelling that differs from the canonical one would name a Workspace none
/// of its own Sessions match.
#[test]
fn the_current_workspace_scope_asks_in_the_servers_reading_of_the_launch_directory() {
    let workspace = workspace_dir();
    let mut application = Application::new(noncanonical_spelling(&workspace), Default::default());
    type_terminal_text(&mut application, "/sessions");

    expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("select /sessions"),
        SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into()),
    );
}

#[test]
fn session_picker_orders_marks_focuses_and_wraps_live_sessions() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (current_id, _, _) = enter_active_session(&mut application, workspace.path());
    let newest_id = SessionId::new();
    let oldest_id = SessionId::new();

    let request = expect_session_list_request(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                shaman::tui::SemanticCommandId::SessionList,
            )))
            .expect("open session picker"),
        SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into()),
    );
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: vec![
                session_summary(
                    oldest_id,
                    workspace.path(),
                    "Oldest work",
                    SessionStatus::Idle,
                    10,
                ),
                session_summary(
                    newest_id,
                    workspace.path(),
                    "Newest work",
                    SessionStatus::Idle,
                    30,
                ),
                session_summary(
                    current_id,
                    workspace.path(),
                    "Current work",
                    SessionStatus::Active,
                    20,
                ),
            ],
        })
        .expect("hydrate session picker");

    let rows = rendered_application_rows(&application);
    assert!(rendered_row(&rows, "Newest work") < rendered_row(&rows, "Current work"));
    assert!(rendered_row(&rows, "Current work") < rendered_row(&rows, "Oldest work"));
    let current_row = rows
        .iter()
        .find(|row| row.contains("Current work"))
        .expect("render current session row");
    assert!(current_row.contains("current"));
    assert!(current_row.contains("active"));
    assert!(current_row.contains('›'));
    for title in ["Newest work", "Current work", "Oldest work"] {
        assert!(
            !rows
                .iter()
                .find(|row| row.contains(title))
                .expect("render session picker row")
                .contains(workspace.path().to_string_lossy().as_ref())
        );
    }
    assert!(rows.join("\n").contains("ago"));

    for _ in 0..2 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Down,
                KeyModifiers::NONE,
            )))
            .expect("wrap session picker selection");
    }
    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("select wrapped session row"),
        ApplicationTransition::ViewAndAttachSession(shaman::protocol::SessionReference::new(
            shaman::protocol::Origin::Local,
            newest_id,
        ))
    );
}

#[test]
fn session_picker_requires_confirmation_and_removes_authoritatively_deleted_session() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let selected_id = SessionId::new();
    let remaining_id = SessionId::new();
    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                selected_id,
                workspace.path(),
                "Delete this session",
                SessionStatus::Idle,
                20,
            ),
            session_summary(
                remaining_id,
                workspace.path(),
                "Keep this session",
                SessionStatus::Idle,
                10,
            ),
        ],
    );

    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('d'),
                KeyModifiers::CONTROL,
            )))
            .expect("request session deletion confirmation"),
        ApplicationTransition::Continue
    );
    let confirming = rendered_application_rows(&application).join("\n");
    assert!(confirming.contains("Press Ctrl+D again to confirm"));
    assert!(confirming.contains("Keep this session"));

    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('d'),
                KeyModifiers::CONTROL,
            )))
            .expect("confirm session deletion"),
        ApplicationTransition::DeleteSession(shaman::protocol::SessionReference::new(
            shaman::protocol::Origin::Local,
            selected_id,
        ))
    );
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SessionDeleted(
            SessionDeleted {
                session_id: selected_id,
            },
        )))
        .expect("apply authoritative session deletion");

    let deleted = rendered_application_rows(&application).join("\n");
    assert!(!deleted.contains("Delete this session"));
    assert!(deleted.contains("Keep this session"));
}

#[test]
fn reconnect_catalog_removes_a_missed_current_session_deletion() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let (current_id, _, _) = enter_active_session(&mut application, workspace.path());
    let remaining_id = SessionId::new();
    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                current_id,
                workspace.path(),
                "Current session",
                SessionStatus::Active,
                20,
            ),
            session_summary(
                remaining_id,
                workspace.path(),
                "Remaining session",
                SessionStatus::Idle,
                10,
            ),
        ],
    );

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Managed(
                ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
                    workspace_paths: Default::default(),
                    revision: SessionCatalogRevision::INITIAL,
                    session_ids: vec![remaining_id],
                    checkout_states: Vec::new(),
                }),
            ))
            .expect("reconcile deletion missed during a catalog disconnect"),
        ApplicationTransition::SessionEnded
    );
    let picker = rendered_application_rows(&application).join("\n");
    assert!(!picker.contains("Current session"));
    assert!(picker.contains("Remaining session"));

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close session picker");
    let landing = rendered_application_rows(&application).join("\n");
    assert!(!landing.contains("Long-running work"));
    assert!(landing.contains("Session ended because it was deleted"));
}

#[test]
fn session_picker_selection_opens_the_target_optimistically_and_keeps_the_old_draft() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (original_id, original_snapshot, _) =
        enter_active_session(&mut application, workspace.path());
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "preserved draft".to_owned(),
        )))
        .expect("type original session draft");
    let target_id = SessionId::new();

    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                original_id,
                workspace.path(),
                "Original session",
                SessionStatus::Active,
                20,
            ),
            session_summary(
                target_id,
                workspace.path(),
                "Target session",
                SessionStatus::Idle,
                10,
            ),
        ],
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("focus target session");
    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("begin target attach"),
        ApplicationTransition::ViewAndAttachSession(shaman::protocol::SessionReference::new(
            shaman::protocol::Origin::Local,
            target_id,
        ))
    );
    let opening = rendered_application_rows(&application).join("\n");
    assert!(!opening.contains("Sessions"));
    assert!(!opening.contains("Long-running work"));

    application
        .handle_event(ApplicationEvent::SessionAttachFailed(
            "target disappeared".to_owned(),
        ))
        .expect("refresh point-in-time session status");
    let failed = rendered_application_rows(&application).join("\n");
    assert!(failed.contains("target disappeared"));
    assert!(!failed.contains("Long-running work"));
    let tiny_failure = rendered_application_rows_at(&application, 28, 5).join("\n");
    assert!(tiny_failure.contains("Error"));
    let short_failure = rendered_application_rows_at(&application, 28, 7).join("\n");
    assert!(short_failure.contains("Error"));

    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                original_id,
                workspace.path(),
                "Original session",
                SessionStatus::Active,
                30,
            ),
            session_summary(
                target_id,
                workspace.path(),
                "Target session",
                SessionStatus::Idle,
                20,
            ),
        ],
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .expect("retry target attach");
    let target_snapshot = failed_session_snapshot(
        target_id,
        PromptId::new(),
        "Target session transcript",
        workspace.path(),
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(target_snapshot))
        .expect("hydrate target session");
    let target = rendered_application_rows(&application).join("\n");
    assert!(target.contains("Target session transcript"));
    assert!(!target.contains("Sessions"));

    application
        .handle_event(ApplicationEvent::SessionAttached(original_snapshot))
        .expect("return to original session");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("preserved draft")
    );
}

#[test]
fn session_picker_searches_titles_and_remembers_all_workspace_scope() {
    let workspace = workspace_dir();
    // A second Workspace this test only names, rooted the way the running
    // platform roots one so the picker draws it back as spelled.
    let other_workspace = named_workspace_path("ws-two");
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        )))
        .expect("open semantic leader");
    let current_request = expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('l'),
                KeyModifiers::NONE,
            )))
            .expect("invoke Ctrl+X L"),
        SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into()),
    );
    let gamma_id = SessionId::new();
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request: current_request.clone(),
            sessions: vec![
                session_summary(
                    SessionId::new(),
                    workspace.path(),
                    "Alpha notes",
                    SessionStatus::Idle,
                    20,
                ),
                session_summary(
                    gamma_id,
                    workspace.path(),
                    "Gamma migration",
                    SessionStatus::Idle,
                    10,
                ),
            ],
        })
        .expect("hydrate current-workspace sessions");
    type_terminal_text(&mut application, "gMg");
    let filtered = rendered_application_rows(&application).join("\n");
    assert!(filtered.contains("Gamma migration"));
    assert!(!filtered.contains("Alpha notes"));

    let all_request = expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::CONTROL,
            )))
            .expect("toggle all workspaces"),
        SessionListScope::AllWorkspaces,
    );
    let loading = rendered_application_rows(&application).join("\n");
    assert!(loading.contains("All workspaces"));
    assert!(loading.contains("Loading"));
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request: current_request,
            sessions: vec![session_summary(
                SessionId::new(),
                workspace.path(),
                "Stale current-workspace result",
                SessionStatus::Idle,
                40,
            )],
        })
        .expect("ignore stale current-workspace result");
    let still_loading = rendered_application_rows(&application).join("\n");
    assert!(still_loading.contains("Loading"));
    assert!(!still_loading.contains("Stale current-workspace result"));
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request: all_request,
            sessions: vec![session_summary(
                gamma_id,
                &other_workspace,
                "Gamma migration",
                SessionStatus::Idle,
                30,
            )],
        })
        .expect("hydrate all-workspace sessions");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(other_workspace.to_string_lossy().as_ref())
    );

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close session picker");
    type_terminal_text(&mut application, "/resume");
    expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("invoke /resume alias"),
        SessionListScope::AllWorkspaces,
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close alias-opened picker");
    type_terminal_text(&mut application, "/continue");
    expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("invoke /continue alias"),
        SessionListScope::AllWorkspaces,
    );
}

/// The picker steps from the Workspace the reader is in to all of them, and,
/// once there is more than one machine to choose among, through each machine's.
/// It offers no other Workspace, as the Sidebar's selector does: it asks for
/// no more than it is narrowed to, so it knows of none.
#[test]
fn the_session_picker_steps_through_the_current_workspace_all_of_them_and_each_machine() {
    let workspace = workspace_dir();
    let here = workspace
        .path()
        .file_name()
        .expect("the workspace is named")
        .to_string_lossy()
        .into_owned();
    let current = SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into());
    let local = (Origin::Local, SessionListScope::AllWorkspaces);
    let studio = (
        Origin::Remote("studio".to_owned()),
        SessionListScope::AllWorkspaces,
    );
    for (remotes, steps) in [
        (
            Vec::new(),
            vec![
                ("All workspaces", vec![local.clone()]),
                (here.as_str(), vec![(Origin::Local, current.clone())]),
            ],
        ),
        (
            vec![remote("studio", RemoteStatus::Available)],
            vec![
                ("All workspaces", vec![local.clone(), studio.clone()]),
                ("This machine", vec![local]),
                ("studio", vec![studio]),
                (here.as_str(), vec![(Origin::Local, current.clone())]),
            ],
        ),
    ] {
        let mut application = Application::new(workspace.path(), Default::default());
        crate::tui_rendering::support::deliver_remotes(&mut application, remotes);
        expect_session_list_request(open_picker(&mut application), current.clone());
        assert_picker_scope(&application, &here);

        for (label, asked) in steps {
            let requests = picker_requests(step_picker_scope(&mut application));
            assert!(
                requests
                    .iter()
                    .all(|request| request.surface() == SessionListSurface::SessionPicker)
            );
            assert_eq!(
                requests
                    .iter()
                    .map(|request| (request.outlook().clone(), request.scope().clone()))
                    .collect::<Vec<_>>(),
                asked,
                "{label} asks no more than it is narrowed to"
            );
            assert_picker_scope(&application, label);
        }
    }
}

/// A picker narrowed to a Remote whose Pairing ends widens to every Workspace
/// and asks for them.
#[test]
fn a_picker_narrowed_to_a_remote_unpaired_falls_back_to_all_workspaces() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    crate::tui_rendering::support::deliver_remotes(
        &mut application,
        vec![remote("studio", RemoteStatus::Available)],
    );
    open_picker(&mut application);
    for _ in 0..3 {
        step_picker_scope(&mut application);
    }
    assert_picker_scope(&application, "studio");

    let asked = picker_requests(crate::tui_rendering::support::deliver_remotes(
        &mut application,
        Vec::new(),
    ));

    assert_picker_scope(&application, "All workspaces");
    assert_eq!(
        asked
            .iter()
            .map(|request| request.outlook().clone())
            .collect::<Vec<_>>(),
        [Origin::Local]
    );
}

/// The same where the Remote fails for good on its own catalog stream.
#[test]
fn a_picker_narrowed_to_a_remote_that_fails_asks_every_workspace_afresh() {
    for status in [RemoteStatus::Behind, RemoteStatus::Revoked] {
        let workspace = workspace_dir();
        let mut application = Application::new(workspace.path(), Default::default());
        crate::tui_rendering::support::deliver_remotes(
            &mut application,
            vec![remote("studio", RemoteStatus::Available)],
        );
        open_picker(&mut application);
        for _ in 0..3 {
            step_picker_scope(&mut application);
        }
        assert_picker_scope(&application, "studio");

        let asked = picker_requests(
            application
                .handle_event(ApplicationEvent::OriginCatalog {
                    outlook: Origin::Remote("studio".to_owned()),
                    event: ManagedEvent::RemoteFailed {
                        status,
                        message: "studio is gone".to_owned(),
                    },
                })
                .expect("lose studio for good"),
        );

        assert_picker_scope(&application, "All workspaces");
        assert_eq!(
            asked
                .iter()
                .map(|request| request.outlook().clone())
                .collect::<Vec<_>>(),
            [Origin::Local],
            "{status:?}"
        );
    }
}

/// An attach refused while the picker stands has it list afresh, and what
/// refused it stands beside the fresh listing.
#[test]
fn a_refused_attach_stays_said_through_the_listing_it_asks_for() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    open_picker(&mut application);
    let request = picker_requests(
        application
            .handle_event(ApplicationEvent::SessionAttachFailed(
                "target disappeared".to_owned(),
            ))
            .expect("refuse the attach"),
    )
    .remove(0);
    let drawn = |application: &Application| rendered_application_rows(application).join("\n");
    assert!(drawn(&application).contains("target disappeared"));

    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: Vec::new(),
        })
        .expect("answer the fresh listing");
    assert!(drawn(&application).contains("target disappeared"));
}

fn open_picker(application: &mut Application) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            shaman::tui::SemanticCommandId::SessionList,
        )))
        .expect("open the session picker")
}

fn step_picker_scope(application: &mut Application) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
        )))
        .expect("step to the picker's next scope")
}

/// The listings `transition` asks of the picker's behalf, a Sidebar's left out.
fn picker_requests(transition: ApplicationTransition) -> Vec<SessionListRequest> {
    match transition {
        ApplicationTransition::ListSessions(request) => vec![request],
        ApplicationTransition::ReconcileCatalogOrigins { requests, .. } => requests,
        other => panic!("expected session listings, not {other:?}"),
    }
    .into_iter()
    .filter(|request| request.surface() == SessionListSurface::SessionPicker)
    .collect()
}

/// Opens the picker on every Workspace with `remotes` paired, answering with
/// what each Server is asked for.
fn open_picker_across(
    application: &mut Application,
    remotes: Vec<Remote>,
) -> Vec<SessionListRequest> {
    crate::tui_rendering::support::deliver_remotes(application, remotes);
    open_picker(application);
    picker_requests(step_picker_scope(application))
}

#[track_caller]
fn assert_picker_scope(application: &Application, label: &str) {
    let rows = rendered_application_rows_at(application, 120, 24);
    assert!(
        rows.iter().any(|row| row.contains(&format!("{label} "))),
        "{label:?}: {rows:#?}"
    );
}

#[test]
fn a_picker_over_all_workspaces_asks_each_origin_and_draws_one_tagged_recency_order() {
    let workspace = workspace_dir();
    // The picker's popup is a fixed width however wide the terminal is drawn,
    // so a Workspace path long enough spends the columns these Titles are
    // asserted on and truncates them away. Two things keep the paths short on
    // every platform: the local Server reports the fixture root as its home, so
    // its own Session labels `~`; and each foreign Session is given a Workspace
    // on its own machine below, rather than borrowing the local tempdir.
    let mut application = connected_application_homed(workspace.path());
    let requests = open_picker_across(
        &mut application,
        vec![
            remote("studio", RemoteStatus::Available),
            remote("sleeping", RemoteStatus::Unavailable),
            remote("revoked", RemoteStatus::Revoked),
        ],
    );
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| {
        request.surface() == SessionListSurface::SessionPicker
            && request.scope() == &SessionListScope::AllWorkspaces
    }));

    for request in requests {
        let sessions = match request.outlook() {
            Origin::Local => vec![session_summary(
                SessionId::new(),
                workspace.path(),
                "Local middle",
                SessionStatus::Idle,
                20,
            )],
            Origin::Remote(name) if name == "studio" => vec![session_summary(
                SessionId::new(),
                &named_workspace_path("studio"),
                "X [studio]",
                SessionStatus::Idle,
                30,
            )],
            Origin::Remote(name) if name == "sleeping" => vec![session_summary(
                SessionId::new(),
                &named_workspace_path("sleeping"),
                "Sleeping oldest",
                SessionStatus::Idle,
                10,
            )],
            outlook => panic!("unexpected origin: {outlook:?}"),
        };
        application
            .handle_event(ApplicationEvent::SessionsListed { request, sessions })
            .expect("merge one origin's session listing");
    }

    let rows = rendered_application_rows_at(&application, 120, 24);
    assert!(rendered_row(&rows, "X [studio]") < rendered_row(&rows, "Local middle"));
    assert!(rendered_row(&rows, "Local middle") < rendered_row(&rows, "Sleeping oldest"));
    let studio_row = rows
        .iter()
        .find(|row| row.contains("X [studio]"))
        .expect("draw the studio session");
    assert_eq!(studio_row.matches("[studio]").count(), 2);
    assert!(
        studio_row.contains('›'),
        "the newest merged row is the initial navigation selection: {studio_row:?}"
    );
    assert!(
        rows.iter()
            .find(|row| row.contains("Sleeping oldest"))
            .expect("draw the sleeping session")
            .contains("[sleeping]")
    );
    assert!(
        !rows
            .iter()
            .find(|row| row.contains("Local middle"))
            .expect("draw the local session")
            .contains("[local]")
    );
    let buffer = rendered_application_buffer(&application, 120, 24);
    let row = rendered_row(&rows, "X [studio]") as u16;
    let tag_columns = rows[usize::from(row)]
        .match_indices("[studio]")
        .map(|(column, _)| column as u16)
        .collect::<Vec<_>>();
    assert_ne!(
        buffer
            .cell((tag_columns[0], row))
            .expect("draw the origin-like text in the title")
            .fg,
        PANDA.muted,
        "title text that resembles an origin tag keeps the row style"
    );
    assert_eq!(
        buffer
            .cell((tag_columns[1], row))
            .expect("draw the actual origin tag")
            .fg,
        PANDA.muted,
        "the foreign origin tag is subdued independently of row focus"
    );
    assert_eq!(
        buffer
            .cell((tag_columns[1], row))
            .expect("draw the actual origin tag")
            .bg,
        buffer
            .cell((tag_columns[0], row))
            .expect("draw the selected row title")
            .bg,
        "the subdued tag keeps the selected row's highlight"
    );

    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("move to the visually next merged row");
    let moved = rendered_application_rows_at(&application, 120, 24);
    assert!(
        moved
            .iter()
            .find(|row| row.contains("Local middle"))
            .expect("draw the local session")
            .contains('›'),
        "navigation follows the same recency order the picker draws: {moved:?}"
    );

    let transition = application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: Origin::Remote("studio".to_owned()),
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Revoked,
                message: "Pairing revoked".to_owned(),
            },
        })
        .expect("end the studio origin");
    let ApplicationTransition::ReconcileCatalogOrigins {
        catalog_origins, ..
    } = transition
    else {
        panic!("ending a background origin reconciles catalog ownership");
    };
    assert!(!catalog_origins.contains(&Origin::Remote("studio".to_owned())));
    assert!(
        !rendered_application_rows_at(&application, 120, 24)
            .join("\n")
            .contains("X [studio]"),
        "an ended origin takes its picker rows with it"
    );
}

#[test]
fn choosing_a_foreign_picker_row_turns_and_opens_without_moving_sidebar_scope() {
    let workspace = workspace_dir();
    // A Workspace on the studio machine, not a subdirectory of the local
    // tempdir. A foreign Origin labels its own paths, and this fixture hands
    // over no paths for `studio`, so its Workspace is drawn exactly as spelled
    // — and the picker's popup is a fixed width however wide the terminal is
    // drawn, so a forty-column Windows temp path here would spend the columns
    // `Foreign work` is asserted on and truncate the Title away.
    let foreign_workspace = named_workspace_path("studio-work");
    let target = SessionId::new();
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings {
                    sidebar: SidebarSettings {
                        initial_visibility: SidebarVisibility::Shown,
                        ..SidebarSettings::default()
                    },
                    ..EffectiveSettings::default()
                },
                pinned: Default::default(),
                diagnostics: Vec::new(),
            },
        )))
        .expect("show the sidebar on its default all-workspaces scope");

    let requests = open_picker_across(
        &mut application,
        vec![remote("studio", RemoteStatus::Available)],
    );
    for request in requests {
        let sessions = match request.outlook() {
            Origin::Local => Vec::new(),
            Origin::Remote(name) if name == "studio" => vec![session_summary(
                target,
                &foreign_workspace,
                "Foreign work",
                SessionStatus::Idle,
                20,
            )],
            outlook => panic!("unexpected origin: {outlook:?}"),
        };
        application
            .handle_event(ApplicationEvent::SessionsListed { request, sessions })
            .expect("merge the origin's sessions");
    }

    let reference =
        shaman::protocol::SessionReference::new(Origin::Remote("studio".to_owned()), target);
    let picker = rendered_application_rows_at(&application, 120, 24);
    assert!(
        picker
            .iter()
            .find(|row| row.contains("Foreign work"))
            .expect("draw the foreign row")
            .contains('›'),
        "the only row is selected: {picker:?}"
    );
    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("choose the foreign session"),
        ApplicationTransition::TurnOutlookAndViewAndAttach {
            catalog_origins: std::collections::HashSet::from([
                Origin::Remote("studio".to_owned(),)
            ]),
            session: reference.clone(),
        }
    );
    let after = rendered_application_rows_at(&application, 120, 24);
    assert!(
        after.iter().any(|row| row.contains("▸ All workspaces")),
        "the sidebar keeps its own scope when the picker turns the outlook: {after:?}"
    );
    let reopened = picker_requests(open_picker(&mut application));
    assert_eq!(
        reopened
            .iter()
            .map(|request| (request.outlook().clone(), request.scope().clone()))
            .collect::<Vec<_>>(),
        [
            (Origin::Local, SessionListScope::AllWorkspaces),
            (
                Origin::Remote("studio".to_owned()),
                SessionListScope::AllWorkspaces
            ),
        ],
        "the session picker keeps its own scope across the turn"
    );
}

#[test]
fn an_open_picker_catches_up_only_the_origin_whose_catalog_moved() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let requests = open_picker_across(
        &mut application,
        vec![remote("studio", RemoteStatus::Available)],
    );
    for request in requests {
        application
            .handle_event(ApplicationEvent::SessionsListed {
                request,
                sessions: Vec::new(),
            })
            .expect("finish the initial merged listing");
    }

    let change_on_studio = |application: &mut Application| {
        application
            .handle_event(ApplicationEvent::OriginCatalog {
                outlook: Origin::Remote("studio".to_owned()),
                event: ManagedEvent::SessionCreated(SessionCreated {
                    session_id: SessionId::new(),
                }),
            })
            .expect("take a background catalog change")
    };
    let caught_up = picker_requests(change_on_studio(&mut application));
    let [request] = caught_up.as_slice() else {
        panic!("the picker should catch up the changed origin alone: {caught_up:?}");
    };
    assert_eq!(request.outlook(), &Origin::Remote("studio".to_owned()));
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request: request.clone(),
            sessions: Vec::new(),
        })
        .expect("finish the catch-up");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close the picker");

    assert_eq!(
        picker_requests(change_on_studio(&mut application)),
        [],
        "a closed picker asks nothing: it asks afresh when next opened"
    );
}

#[test]
fn a_terminal_remote_failure_does_not_touch_an_independently_scoped_picker() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    open_session_picker_with(
        &mut application,
        vec![session_summary(
            SessionId::new(),
            workspace.path(),
            "Keep local",
            SessionStatus::Idle,
            10,
        )],
    );

    application
        .handle_event(ApplicationEvent::OriginCatalog {
            outlook: Origin::Remote("studio".to_owned()),
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Revoked,
                message: "Pairing revoked".to_owned(),
            },
        })
        .expect("end an unrelated remote");

    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Keep local"),
        "an ended remote removes only its own rows"
    );
}

#[test]
fn session_picker_switching_restores_each_transcript_viewport() {
    let workspace = workspace_dir();
    let first_id = SessionId::new();
    let first_snapshot = navigable_session_snapshot(first_id, workspace.path(), 8);
    let second_id = SessionId::new();
    let second_snapshot = navigable_session_snapshot(second_id, workspace.path(), 3);
    let mut application = Application::new(workspace.path(), Default::default());
    application
        .handle_event(ApplicationEvent::SessionAttached(first_snapshot.clone()))
        .expect("attach first session");
    rendered_application_rows_at(&application, 72, 18);
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::PageUp,
            KeyModifiers::NONE,
        )))
        .expect("page into first session history");
    let first_history = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(first_history.contains("Latest"));

    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                first_id,
                workspace.path(),
                "First session",
                SessionStatus::Idle,
                20,
            ),
            session_summary(
                second_id,
                workspace.path(),
                "Second session",
                SessionStatus::Idle,
                10,
            ),
        ],
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("focus second session");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .expect("select second session");
    application
        .handle_event(ApplicationEvent::SessionAttached(second_snapshot))
        .expect("hydrate second session");
    assert!(
        rendered_application_rows_at(&application, 72, 18)
            .join("\n")
            .contains("Agent section 3")
    );

    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                second_id,
                workspace.path(),
                "Second session",
                SessionStatus::Idle,
                30,
            ),
            session_summary(
                first_id,
                workspace.path(),
                "First session",
                SessionStatus::Idle,
                20,
            ),
        ],
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("focus first session");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .expect("select first session");
    application
        .handle_event(ApplicationEvent::SessionAttached(first_snapshot))
        .expect("rehydrate first session");
    let restored = rendered_application_rows_at(&application, 72, 18).join("\n");
    assert!(restored.contains("Latest"));
    assert!(!restored.contains("Agent section 8"));
}

#[test]
fn session_picker_stays_searchable_at_supported_small_terminal_sizes() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let request = expect_session_list_request(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                shaman::tui::SemanticCommandId::SessionList,
            )))
            .expect("open session picker"),
        SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into()),
    );
    let loading = rendered_application_rows_at(&application, 28, 5).join("\n");
    assert!(loading.contains("Sessions"));
    assert!(loading.contains("Loading"));

    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: vec![
                session_summary(
                    SessionId::new(),
                    workspace.path(),
                    "Alpha",
                    SessionStatus::Idle,
                    10,
                ),
                session_summary(
                    SessionId::new(),
                    workspace.path(),
                    "Beta",
                    SessionStatus::Active,
                    20,
                ),
            ],
        })
        .expect("hydrate session picker");
    assert!(
        rendered_application_rows_at(&application, 28, 5)
            .join("\n")
            .contains("Beta")
    );
    type_terminal_text(&mut application, "alp");
    assert!(
        rendered_application_rows_at(&application, 28, 5)
            .join("\n")
            .contains("Alpha")
    );
    let narrow = rendered_application_rows_at(&application, 43, 10).join("\n");
    assert!(narrow.contains("Search: alp"));
    assert!(narrow.contains("Ctrl+A"));
}

#[test]
fn session_picker_scroll_window_keeps_the_current_session_visible() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let current_id = SessionId::new();
    application
        .handle_event(ApplicationEvent::SessionAttached(failed_session_snapshot(
            current_id,
            PromptId::new(),
            "Current transcript",
            workspace.path(),
        )))
        .expect("attach current session");
    let newest_id = SessionId::new();
    let mut sessions = (1..=12)
        .map(|index| {
            session_summary(
                if index == 12 {
                    newest_id
                } else {
                    SessionId::new()
                },
                workspace.path(),
                &format!("Recent session {index}"),
                SessionStatus::Idle,
                100 + index,
            )
        })
        .collect::<Vec<_>>();
    sessions.push(session_summary(
        current_id,
        workspace.path(),
        "Current session",
        SessionStatus::Idle,
        1,
    ));
    open_session_picker_with(&mut application, sessions);

    let picker = rendered_application_rows_at(&application, 80, 15).join("\n");
    assert!(picker.contains("Current session"));
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        )))
        .expect("wrap from current session to newest session");
    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("select wrapped newest session"),
        ApplicationTransition::ViewAndAttachSession(shaman::protocol::SessionReference::new(
            shaman::protocol::Origin::Local,
            newest_id,
        ))
    );
}

#[test]
fn unreadable_session_picker_rows_remain_navigable_without_attaching() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let mut sessions = vec![session_summary(
        SessionId::new(),
        workspace.path(),
        "Readable session",
        SessionStatus::Idle,
        100,
    )];
    sessions.extend((1..=12).map(|index| {
        SessionListItem::Unreadable(UnreadableSessionSummary {
            id: SessionId::new(),
            title: format!("Unreadable session {index}"),
            created_at: SessionTimestamp(1),
            updated_at: SessionTimestamp(100 - index),
            workspace: Some(Workspace::directory(workspace.path().to_owned())),
        })
    }));
    open_session_picker_with(&mut application, sessions);

    for _ in 0..12 {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Down,
                KeyModifiers::NONE,
            )))
            .expect("navigate through unreadable sessions");
    }
    let picker = rendered_application_rows_at(&application, 80, 10).join("\n");
    let oldest = picker
        .lines()
        .find(|row| row.contains("Unreadable session 12"))
        .expect("selected unreadable session is scrolled into view");
    assert!(oldest.contains("[unreadable]"));
    assert!(oldest.contains('›'));
    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )))
            .expect("unreadable session has no attach action"),
        ApplicationTransition::Continue
    );
}

#[test]
fn session_picker_reserves_required_metadata_before_truncating_long_titles() {
    let workspace = workspace_dir();
    let current_id = SessionId::new();
    let mut application = Application::new(workspace.path(), Default::default());
    let mut snapshot = failed_session_snapshot(
        current_id,
        PromptId::new(),
        "Current transcript",
        workspace.path(),
    );
    snapshot.session.status = SessionStatus::Active;
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach current active session");
    let current_request = expect_session_list_request(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                shaman::tui::SemanticCommandId::SessionList,
            )))
            .expect("open session picker"),
        SessionListScope::CurrentWorkspace((workspace.path().to_owned()).into()),
    );
    let all_request = expect_session_list_request(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('a'),
                KeyModifiers::CONTROL,
            )))
            .expect("toggle all workspaces"),
        SessionListScope::AllWorkspaces,
    );
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request: current_request,
            sessions: vec![session_summary(
                SessionId::new(),
                workspace.path(),
                "stale",
                SessionStatus::Idle,
                20,
            )],
        })
        .expect("ignore previous scope result");
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request: all_request,
            sessions: vec![session_summary(
                current_id,
                std::path::Path::new("/a/very/long/workspace/path/remote-two"),
                "A deliberately enormous session title that must yield to metadata",
                SessionStatus::Active,
                10,
            )],
        })
        .expect("hydrate all-workspace session");

    let rows = rendered_application_rows_at(&application, 80, 15);
    let row = rows
        .iter()
        .find(|row| row.contains("current"))
        .expect("render current session metadata");
    assert!(row.contains("active"));
    assert!(row.contains("ago"));
    assert!(row.contains("remote-two"));

    let intermediate_rows = rendered_application_rows_at(&application, 50, 15);
    let intermediate_row = intermediate_rows
        .iter()
        .find(|row| row.contains("current"))
        .expect("render current session metadata at intermediate width");
    assert!(intermediate_row.contains("active"));
    assert!(intermediate_row.contains("ago"));
    assert!(intermediate_row.contains("-two"));
}

#[test]
fn session_picker_consumes_input_before_hidden_composer_actions() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (session_id, _, _) = enter_active_session(&mut application, workspace.path());
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "do not submit this draft".to_owned(),
        )))
        .expect("type session draft");
    open_session_picker_with(
        &mut application,
        vec![session_summary(
            session_id,
            workspace.path(),
            "Current session",
            SessionStatus::Active,
            10,
        )],
    );

    assert_eq!(
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::ALT,
            )))
            .expect("picker consumes hidden queue submission binding"),
        ApplicationTransition::Continue
    );
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close session picker");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("do not submit this draft")
    );
}

/// A Title landing while the picker is open moves the row it names in place:
/// the reader is never carried away from the row they were about to open.
#[test]
fn a_title_arriving_while_the_picker_is_open_lands_on_its_row() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let derived_id = SessionId::new();
    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                derived_id,
                workspace.path(),
                "the reasoning group keeps flickering when",
                SessionStatus::Idle,
                20,
            ),
            session_summary(
                SessionId::new(),
                workspace.path(),
                "Untouched session",
                SessionStatus::Idle,
                10,
            ),
        ],
    );

    application
        .handle_event(ApplicationEvent::Managed(
            ManagedEvent::SessionTitleChanged(SessionTitleChanged {
                session_id: derived_id,
                title: "Reasoning group flicker fixed".to_owned(),
                title_pending: false,
                icon: Some("md-bug".to_owned()),
            }),
        ))
        .expect("apply a derived title and icon");

    let retitled = rendered_application_rows(&application);
    let derived_row = retitled
        .iter()
        .find(|row| row.contains("Reasoning group flicker fixed"))
        .expect("redraw the retitled session's row");
    // In place: the row keeps the position and the focus it had, so a Title
    // landing under a reader's eyes never moves what they were about to open.
    assert!(derived_row.contains('›'));
    assert!(
        rendered_row(&retitled, "Reasoning group flicker fixed")
            < rendered_row(&retitled, "Untouched session")
    );
    assert!(
        !retitled
            .join("\n")
            .contains("the reasoning group keeps flickering when")
    );
}

/// Every Session picker row spends its first two columns on the marker naming
/// the selected row, so what a row draws of its own begins just past them.
const SESSION_ROW_MARKER_WIDTH: u16 = 2;

/// The glyph `md-bug` resolves to, written out rather than read through
/// `shaman_icons`, so these tests see the very glyph the TUI draws.
const MD_BUG: char = '\u{f00e4}';

#[test]
fn session_picker_draws_an_icon_beside_its_title_and_leaves_a_session_without_one_where_it_was() {
    let workspace = workspace_dir();
    let derived_id = SessionId::new();
    let underived_id = SessionId::new();
    let mut mixed = client_showing_icons(workspace.path());
    open_session_picker_with(
        &mut mixed,
        vec![
            icon_session_summary(
                derived_id,
                workspace.path(),
                "Reasoning group flicker fixed",
                "md-bug",
                20,
            ),
            session_summary(
                underived_id,
                workspace.path(),
                "look at this stack trace",
                SessionStatus::Idle,
                10,
            ),
        ],
    );

    let rows = rendered_application_rows(&mixed);
    assert!(
        rows.iter()
            .find(|row| row.contains("Reasoning group flicker fixed"))
            .expect("render the session with an icon")
            .contains(MD_BUG),
        "a session with an icon draws it on its title's row"
    );
    assert!(
        !rows
            .iter()
            .find(|row| row.contains("look at this stack trace"))
            .expect("render the session without an icon")
            .contains(MD_BUG),
        "an icon belongs to one session's row and no other"
    );
    // Both rows begin at the same place: the box's own left edge, which the
    // search line above them starts at, plus the two columns every row spends
    // on its selection marker. An Icon takes the front of the row it belongs
    // to, and the row without one holds no cell open where an Icon would have
    // gone — it is drawn exactly as it was before Icons existed.
    let mixed_buffer = rendered_application_buffer(&mixed, 80, 15);
    let first_column = text_position(&mixed_buffer, "Search:").0 + SESSION_ROW_MARKER_WIDTH;
    assert_eq!(
        text_position(&mixed_buffer, &MD_BUG.to_string()).0,
        first_column,
        "an icon draws at the front of its own row"
    );
    assert!(
        text_position(&mixed_buffer, "Reasoning group flicker fixed").0 > first_column,
        "the title it stands for follows it"
    );
    assert_eq!(
        text_position(&mixed_buffer, "look at this").0,
        first_column,
        "a session without an icon draws where it always did"
    );

    // The Icon costs its own columns and no more, so a Title still reads at
    // the narrowest terminal the picker supports.
    let narrow = rendered_application_rows_at(&mixed, 28, 8);
    assert!(
        narrow
            .iter()
            .find(|row| row.contains("Reasoning"))
            .expect("render the session with an icon on a narrow terminal")
            .contains(MD_BUG)
    );
    assert!(narrow.join("\n").contains("look at this"));
}

/// The Icon beside a Session's Title is drawn in the picker only where the
/// reader asked for one, and a row left without it reads exactly as the row
/// of a Session that never had one. An Icon Catalog name the Catalog no
/// longer carries draws exactly as no Icon at all.
#[test]
fn a_session_picker_row_draws_its_icon_only_where_the_setting_shows_them() {
    let workspace = workspace_dir();
    let sessions = || {
        vec![icon_session_summary(
            SessionId::new(),
            workspace.path(),
            "Reasoning group flicker fixed",
            "md-bug",
            20,
        )]
    };

    let mut hidden = Application::new(workspace.path(), Default::default());
    open_session_picker_with(&mut hidden, sessions());
    let drawn = rendered_application_rows(&hidden);
    let row = drawn
        .iter()
        .find(|row| row.contains("Reasoning group flicker fixed"))
        .expect("render the session")
        .clone();
    assert!(
        !row.contains(MD_BUG),
        "a session's name carries no icon until the reader asks for one: {row:?}"
    );
    let buffer = rendered_application_buffer(&hidden, 80, 15);
    assert_eq!(
        text_position(&buffer, "Reasoning group flicker fixed").0,
        text_position(&buffer, "Search:").0 + SESSION_ROW_MARKER_WIDTH,
        "and its title holds no cell open where an icon would have gone"
    );

    let mut shown = client_showing_icons(workspace.path());
    open_session_picker_with(&mut shown, sessions());
    assert!(
        rendered_application_rows(&shown)
            .iter()
            .find(|row| row.contains("Reasoning group flicker fixed"))
            .expect("render the session")
            .contains(MD_BUG),
        "and the icon leads the row once they have"
    );

    let mut unknown = client_showing_icons(workspace.path());
    open_session_picker_with(
        &mut unknown,
        vec![icon_session_summary(
            SessionId::new(),
            workspace.path(),
            "Unresolved icon session",
            "md-not-a-glyph",
            20,
        )],
    );
    let row = rendered_application_rows(&unknown)
        .into_iter()
        .find(|row| row.contains("Unresolved icon session"))
        .expect("render the session");
    assert!(
        !row.contains(MD_BUG),
        "an icon catalog name the catalog no longer carries draws as no icon at all: {row:?}"
    );
}

#[test]
fn session_picker_search_matches_the_words_of_a_title_and_never_the_icon_beside_it() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    open_session_picker_with(
        &mut application,
        vec![
            icon_session_summary(
                SessionId::new(),
                workspace.path(),
                "Rocket telemetry parsed",
                "md-bug",
                20,
            ),
            icon_session_summary(
                SessionId::new(),
                workspace.path(),
                "Ledger reconciliation",
                "dev-rust",
                10,
            ),
        ],
    );

    type_terminal_text(&mut application, "rocket");
    let by_word = rendered_application_rows(&application).join("\n");
    assert!(by_word.contains("Rocket telemetry parsed"));
    assert!(!by_word.contains("Ledger reconciliation"));

    for _ in 0.."rocket".len() {
        application
            .handle_terminal_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Backspace,
                KeyModifiers::NONE,
            )))
            .expect("clear the session picker search");
    }
    type_terminal_text(&mut application, "md-bug");
    let by_icon_name = rendered_application_rows(&application).join("\n");
    assert!(
        by_icon_name.contains("No sessions found"),
        "an icon catalog name is carried beside a title and is never matched against"
    );
    assert!(!by_icon_name.contains("Rocket telemetry parsed"));
}

fn session_summary(
    session_id: SessionId,
    workspace: &std::path::Path,
    title: &str,
    status: SessionStatus,
    updated_at: u64,
) -> SessionListItem {
    SessionListItem::Readable(Box::new(SessionSummary {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        checkout_state: None,
        session: Session {
            pending_move: None,
            checkout: None,
            context_fill: None,
            prompt_cache: None,
            id: session_id,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.to_owned(),
            },
            workspace: Workspace::directory(workspace.to_owned()),
            agent_selection: None,
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status,
            working_since: None,
            monitoring_since: None,
            parent: None,
            remote_parent: None,
        },
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(updated_at),
    }))
}

/// A Session listing entry whose derivation already landed, so it carries an
/// Icon Catalog name beside its Title.
fn icon_session_summary(
    session_id: SessionId,
    workspace: &std::path::Path,
    title: &str,
    icon: &str,
    updated_at: u64,
) -> SessionListItem {
    match session_summary(
        session_id,
        workspace,
        title,
        SessionStatus::Idle,
        updated_at,
    ) {
        SessionListItem::Readable(summary) => SessionListItem::Readable(Box::new(SessionSummary {
            icon: Some(icon.to_owned()),
            ..*summary
        })),
        unreadable => unreadable,
    }
}

/// A client whose reader has turned Icons on, which is what a test about a
/// row that draws one asks for: a Session's name carries no Icon until the
/// Setting says it does. The Sidebar is left down, so the picker is the only
/// thing on screen listing Sessions.
fn client_showing_icons(workspace: &std::path::Path) -> Application {
    let mut application = Application::new(workspace, Default::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings {
                    appearance: shaman::protocol::AppearanceSettings {
                        show_icons: true,
                        ..EffectiveSettings::default().appearance
                    },
                    sidebar: SidebarSettings {
                        initial_visibility: SidebarVisibility::Hidden,
                        ..SidebarSettings::default()
                    },
                    ..EffectiveSettings::default()
                },
                pinned: Default::default(),
                diagnostics: Vec::new(),
            },
        )))
        .expect("receive the effective-settings snapshot");
    application
}

fn remote(name: &str, status: RemoteStatus) -> Remote {
    Remote {
        edit_revision: Default::default(),
        name: name.to_owned(),
        fingerprint: format!("{name}-fingerprint"),
        ways: Vec::new(),
        status,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    }
}

fn open_session_picker_with(application: &mut Application, sessions: Vec<SessionListItem>) {
    let workspace = sessions
        .first()
        .and_then(SessionListItem::workspace)
        .map(|workspace| workspace.path.clone())
        .unwrap_or_else(|| std::env::current_dir().expect("read current workspace"));
    let request = expect_session_list_request(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                shaman::tui::SemanticCommandId::SessionList,
            )))
            .expect("open session picker"),
        SessionListScope::CurrentWorkspace((workspace).into()),
    );
    application
        .handle_event(ApplicationEvent::SessionsListed { request, sessions })
        .expect("hydrate session picker");
}

fn expect_session_list_request(
    transition: ApplicationTransition,
    expected_scope: SessionListScope,
) -> SessionListRequest {
    let ApplicationTransition::ListSessions(request) = transition else {
        panic!("expected session listing transition");
    };
    assert_eq!(request.scope(), &expected_scope);
    request
}

#[test]
fn the_pointer_focuses_a_session_and_pressing_one_opens_it_as_enter_does() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (current_id, _, _) = enter_active_session(&mut application, workspace.path());
    let newest_id = SessionId::new();
    let oldest_id = SessionId::new();
    open_session_picker_with(
        &mut application,
        vec![
            session_summary(
                oldest_id,
                workspace.path(),
                "Oldest work",
                SessionStatus::Idle,
                10,
            ),
            session_summary(
                newest_id,
                workspace.path(),
                "Newest work",
                SessionStatus::Idle,
                30,
            ),
            session_summary(
                current_id,
                workspace.path(),
                "Current work",
                SessionStatus::Active,
                20,
            ),
        ],
    );
    let cell = |application: &Application, title: &str| {
        text_position(&rendered_application_buffer(application, 80, 15), title)
    };
    assert!(application.wants_pointer_motion());

    let oldest = cell(&application, "Oldest work");
    assert!(point_at(&mut application, oldest));
    let rows = rendered_application_rows(&application);
    assert!(rows[rendered_row(&rows, "Oldest work")].contains('›'));
    assert!(!rows[rendered_row(&rows, "Current work")].contains('›'));

    let newest = cell(&application, "Newest work");
    assert_eq!(
        left_click_at(&mut application, newest),
        ApplicationTransition::ViewAndAttachSession(shaman::protocol::SessionReference::new(
            Origin::Local,
            newest_id,
        ))
    );
}
