//! Application shell: connection lifecycle views and responsive layout degradation.

use crate::support::{
    PANDA, connected_application, connected_application_with_terminal_facts, enter_session,
    failed_session_snapshot, fixture_instance_id, model_descriptor, navigable_session_snapshot,
    ready_health, remote_granting, rendered_application_buffer, rendered_application_rows,
    rendered_application_rows_at, rendered_row, rendered_rows, text_position, type_terminal_text,
    workspace_dir,
};
use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman_managed_client::{ManagedEvent, RecoveryStatus};
use shaman_protocol::{
    Activity, AgentSelection, LandingChoice, LandingMachine, LandingMemory, LandingWorkspace,
    ModelAvailability, ModelCatalog, ModelId, Origin, PeerGrantPreset, PromptId,
    ProviderCatalogStatus, ProviderId, ProviderModelCatalog, Remote, RemoteStatus, ServerShutdown,
    SessionId, SessionStatus, SessionTimestamp, ShutdownReason, TurnStatus, Workspace,
};
use shaman_tui::{
    Application, ApplicationEvent, ApplicationTransition, CommandId, TerminalFacts,
    command_for_terminal_event,
};
use std::time::Duration;
use uuid::Uuid;

fn rendered_state_rows(application: &Application) -> Vec<String> {
    rendered_rows(|frame| application.render(frame))
}

/// The first column the main view owns in a rendered frame. A Sidebar rule
/// runs through every row; without one, the main view begins at the terminal's
/// own left edge.
fn main_view_left(rows: &[String]) -> usize {
    let width = rows.first().map_or(0, |row| row.chars().count());
    (0..width)
        .find(|column| {
            rows.iter()
                .all(|row| row.chars().nth(*column) == Some('\u{2502}'))
        })
        .map_or(0, |divider| divider + 1)
}

/// A client reads its launching Workspace the way the server reads one, and a
/// directory that cannot be read that way is not a reason to refuse to start:
/// the client stands on the path as given, and the Landing says so.
#[test]
fn a_launch_directory_that_cannot_be_canonicalized_still_starts_on_the_path_as_given() {
    let root = tempfile::tempdir().expect("create fixture root");
    let missing = root.path().join("missing");

    let application = connected_application(&missing);

    let landing = rendered_application_rows_at(&application, 100, 20).join("\n");
    assert!(
        !landing.contains("▀█▙▟█▙▟█▀"),
        "the client starts on the workspace it cannot read: {landing:?}"
    );
    assert!(
        landing.contains(missing.to_string_lossy().as_ref()),
        "and the label below the composer says where, by the spelling the client was given: {landing:?}"
    );
    assert!(!landing.contains("Workspace "), "{landing}");
}

fn connected_state(instance_id: Uuid, pid: u32) -> Application {
    let mut application = Application::default();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(instance_id, pid),
        )))
        .expect("connect Application");
    application
}

#[test]
fn headless_application_handles_terminal_and_managed_events_through_the_production_renderer() {
    let instance_id =
        Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002").expect("parse fixture instance ID");
    let mut application = Application::default();

    let managed_transition = application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(instance_id, 42_424),
        )))
        .expect("handle connected event");
    assert!(matches!(
        &managed_transition,
        ApplicationTransition::ResolveWorkspace {
            origin: shaman_protocol::Origin::Local,
            ..
        }
    ));
    crate::support::answer_workspace_resolution(&mut application, managed_transition);

    let screen = rendered_application_rows(&application).join("\n");
    assert!(!screen.contains("▀█▙▟█▙▟█▀"));
    assert!(screen.contains("Type a prompt"));
    assert!(screen.contains("Connected"));
    assert!(screen.contains("pid 42424"));
    assert!(screen.contains("c2f03bd2"));

    let insert = command_for_terminal_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::NONE,
    )))
    .expect("map terminal input to a semantic command");
    assert_eq!(insert, CommandId::InsertText("q".to_owned()));
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(insert))
            .expect("insert printable input"),
        ApplicationTransition::Continue
    );
    let quit = command_for_terminal_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )))
    .expect("map Ctrl+C to a semantic command");
    assert_eq!(quit, CommandId::ClearOrExit);
    let clear_transition = application
        .handle_event(ApplicationEvent::Command(quit))
        .expect("handle terminal command");
    assert_eq!(clear_transition, ApplicationTransition::Continue);
    let terminal_transition = application
        .handle_event(ApplicationEvent::Command(CommandId::ClearOrExit))
        .expect("handle terminal command after clearing the composer");
    assert_eq!(terminal_transition, ApplicationTransition::Exit);
}

#[test]
fn a_client_opening_begins_with_the_agent_remembered_once_its_models_are_known() {
    let workspace = workspace_dir();
    let selected = AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-remembered"),
        options: Vec::new(),
    };
    let mut application = Application::new(workspace.path(), Default::default());
    for event in [
        ManagedEvent::Connected(ready_health(fixture_instance_id(), 42_424)),
        ManagedEvent::LandingMemory(Box::new(LandingMemory {
            agent_selection: Some(selected.clone()),
            ..LandingMemory::default()
        })),
    ] {
        application
            .handle_event(ApplicationEvent::Managed(event))
            .expect("connect to a server remembering an agent selection");
    }

    let before_catalog = rendered_application_rows_at(&application, 100, 16).join("\n");
    assert!(
        !before_catalog.contains("gpt-remembered"),
        "{before_catalog}"
    );
    assert!(
        !before_catalog.contains("Agent unavailable"),
        "{before_catalog}"
    );
    let ApplicationTransition::ListModels(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            shaman_tui::SemanticCommandId::ModelList,
        )))
        .expect("open the model picker")
    else {
        panic!("the model picker should request the catalog");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("codex"),
                    display_name: "Codex".to_owned(),
                    models: vec![model_descriptor(
                        "codex",
                        "gpt-remembered",
                        "Remembered GPT",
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
        .expect("load matching model catalog");
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )))
        .expect("close the model picker without changing the selection");
    let after_catalog = rendered_application_rows_at(&application, 100, 16).join("\n");
    assert!(
        after_catalog.contains("Remembered GPT"),
        "the catalog names the persisted model as soon as it is heard: {after_catalog}"
    );
    assert!(!after_catalog.contains("codex · gpt-remembered"));

    type_terminal_text(&mut application, "Use the remembered agent");
    let ApplicationTransition::CreateSession(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::SubmitSteer))
        .expect("submit with persisted landing agent selection")
    else {
        panic!("landing prompt should create a session");
    };
    assert_eq!(request.agent_selection, Some(selected));
}

/// Whatever was last chosen on the landing, and however a remote chosen there
/// stands now, a TUI begins in the directory it was launched in and says
/// nothing of them.
#[test]
fn a_client_opens_in_its_launch_directory_whatever_was_last_chosen() {
    let launched = workspace_dir();
    let elsewhere = workspace_dir();
    let studio = LandingMachine::Remote {
        fingerprint: "aa".to_owned(),
    };
    let chosen_on = |machine: &LandingMachine| {
        vec![
            LandingChoice::Machine(machine.clone()),
            LandingChoice::Workspace(LandingWorkspace {
                machine: machine.clone(),
                workspace_id: Workspace::directory(elsewhere.path().to_path_buf()).id,
                path: elsewhere.path().to_path_buf(),
            }),
        ]
    };
    let paired = |status| {
        vec![Remote {
            fingerprint: "aa".to_owned(),
            status,
            ..remote_granting("studio", Some(PeerGrantPreset::Full.grant()))
        }]
    };
    for (what, choices, remotes) in [
        ("nothing", Vec::new(), Vec::new()),
        (
            "a workspace here",
            chosen_on(&LandingMachine::ThisMachine),
            Vec::new(),
        ),
        (
            "a remote that answers",
            chosen_on(&studio),
            paired(RemoteStatus::Available),
        ),
        (
            "a remote out of reach",
            chosen_on(&studio),
            paired(RemoteStatus::Unavailable),
        ),
        ("a remote no longer paired", chosen_on(&studio), Vec::new()),
    ] {
        let mut memory = LandingMemory::default();
        for choice in choices {
            memory.remember(choice);
        }
        let mut application = connected_application(launched.path());
        for event in [
            ManagedEvent::Remotes(remotes),
            ManagedEvent::LandingMemory(Box::new(memory)),
        ] {
            let transition = application
                .handle_event(ApplicationEvent::Managed(event))
                .expect("hear what was chosen");
            assert!(
                !matches!(transition, ApplicationTransition::MoveLanding { .. }),
                "{what}: {transition:?}"
            );
        }
        let model = application.client_model();
        assert_eq!(*model.landing_origin(), Origin::Local, "{what}");
        assert_eq!(
            model.landing().source_directory(),
            dunce::canonicalize(launched.path()).expect("read the launch directory"),
            "{what}"
        );
        assert_eq!(model.composer_line(), None, "{what}");
    }
}

#[test]
fn connecting_view_exposes_connection_state_before_a_snapshot_arrives() {
    let screen = rendered_state_rows(&Application::default()).join("\n");

    assert!(!screen.contains("▀█▙▟█▙▟█▀"));
    assert!(screen.contains("Type a prompt"));
    assert!(screen.contains("Connecting to Shaman server..."));
}

#[test]
fn connected_view_centers_the_landing_composer_and_shows_server_identity() {
    let instance_id =
        Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002").expect("parse fixture instance ID");
    let state = connected_state(instance_id, 42_424);

    let screen = rendered_state_rows(&state).join("\n");
    assert!(!screen.contains("▀█▙▟█▙▟█▀"));
    assert!(screen.contains("Type a prompt"));
    assert!(screen.contains("Connected"));
    assert!(screen.contains("pid 42424"));
    assert!(screen.contains("c2f03bd2"));
}

#[test]
fn landing_centers_the_logo_and_composer_together_as_the_draft_grows() {
    let workspace = workspace_dir();
    for draft in ["", "one\ntwo\nthree\nfour"] {
        let mut application = connected_application(workspace.path());
        let mut settings = shaman_protocol::EffectiveSettings::default();
        settings.appearance.landing_page = shaman_protocol::LandingPage::Fancy;
        crate::support::deliver_settings(&mut application, settings);
        type_terminal_text(&mut application, draft);
        for (width, height) in [(80, 20), (80, 21), (100, 20)] {
            let rows = rendered_application_rows_at(&application, width, height);
            let logo_top = rendered_row(&rows, "▄▖  ▗█▖  ▗▄");
            let logo_bottom = rendered_row(&rows, "▝█▘");
            let composer_top = rendered_row(&rows, "┌");
            let composer_bottom = rendered_row(&rows, "└");
            let footer = rendered_row(&rows, "Connected");
            let below = footer - composer_bottom - 2;
            assert!(
                logo_top.abs_diff(below) <= 1,
                "logo, composer, and workspace share equal space above and below: {rows:?}"
            );
            assert_eq!(logo_bottom - logo_top, 6);
            assert_eq!(composer_top - logo_bottom, 2, "one blank row before input");
            let main_left = main_view_left(&rows);
            let logo_left = rows[logo_top..=logo_bottom]
                .iter()
                .filter_map(|row| {
                    row.chars()
                        .enumerate()
                        .skip(main_left)
                        .find_map(|(column, character)| (character != ' ').then_some(column))
                })
                .min()
                .unwrap();
            let logo_right = rows[logo_top..=logo_bottom]
                .iter()
                .map(|row| row.trim_end().chars().count())
                .max()
                .unwrap();
            assert!(
                (logo_left - main_left).abs_diff(width as usize - logo_right) <= 1,
                "the logo sits at the main view's center"
            );
        }

        // A settings update removes the whole brand area and recenters the
        // existing draft without changing its contents.
        crate::support::deliver_settings(
            &mut application,
            shaman_protocol::EffectiveSettings::default(),
        );
        for (width, height) in [(80, 20), (80, 21), (43, 20)] {
            let rows = rendered_application_rows_at(&application, width, height);
            assert!(!rows.join("\n").contains("▀█▙▟█▙▟█▀"));
            let composer_top = rendered_row(&rows, "┌");
            let composer_bottom = rendered_row(&rows, "└");
            let footer = rendered_row(&rows, "Connected");
            assert!(composer_top.abs_diff(footer - composer_bottom - 2) <= 1);
            for line in draft.lines() {
                assert!(rows.iter().any(|row| row.contains(line)));
            }
        }
    }
}

#[test]
fn landing_shell_degrades_by_priority_without_sacrificing_the_composer() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let mut settings = shaman_protocol::EffectiveSettings::default();
    settings.appearance.landing_page = shaman_protocol::LandingPage::Fancy;
    crate::support::deliver_settings(&mut application, settings);
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Keep the composer usable".to_owned(),
        )))
        .expect("type a landing draft");

    let wide = rendered_application_rows_at(&application, 80, 16).join("\n");
    for content in ["Keep the composer usable", "Agent un…", "Connected"] {
        assert!(
            wide.contains(content),
            "the sidebar-narrowed main view omitted {content:?}"
        );
    }
    assert!(
        !wide.contains("Agent unavailable"),
        "the main view degrades the long footer label before sacrificing the composer: {wide}"
    );
    assert!(!wide.contains("Workspace "), "{wide}");

    assert!(wide.contains("▀█▙▟█▙▟█▀"));
    assert!(!wide.contains("What would you like to work on?"));

    let narrow = rendered_application_rows_at(&application, 43, 10).join("\n");
    for core in ["Keep the composer usable", "Agent unavailable", "Connected"] {
        assert!(
            narrow.contains(core),
            "narrow landing frame omitted {core:?}"
        );
    }
    assert!(!narrow.contains("▀█▙▟█▙▟█▀"));
    for secondary in ["Workspace", "Provider", "Model", "Enter submit"] {
        assert!(
            !narrow.contains(secondary),
            "narrow landing frame retained secondary metadata {secondary:?}"
        );
    }

    let short = rendered_application_rows_at(&application, 80, 6).join("\n");
    assert!(!short.contains("Shaman"));
    assert!(!short.contains("▀█▙▟█▙▟█▀"));
    assert!(short.contains("Keep the composer usable"));
    assert!(short.contains("Connected"));

    let too_small = rendered_application_rows_at(&application, 24, 4).join("\n");
    assert!(too_small.contains("Terminal too small"));
    assert!(!too_small.contains("Keep the composer usable"));
    assert!(!too_small.contains("Type a prompt"));
}

#[test]
fn working_indicator_is_the_transient_tail_of_the_transcript() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Keep the transcript visible",
        workspace.path(),
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot.turns[0].status = TurnStatus::Active;
    let activity_id = snapshot.activities[0].id();
    snapshot.activities[0] = Activity::Status {
        id: activity_id,
        turn_id: snapshot.turns[0].id,
        text: "Provider activity".to_owned(),
    };

    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach working session");
    let rows = rendered_application_rows_at(&application, 100, 16);
    let transcript_tail = rendered_row(&rows, "Provider activity");
    let indicator = rendered_row(&rows, "Working (0s • Esc to interrupt)");
    assert_eq!(
        indicator,
        transcript_tail + 2,
        "one empty row separates the working indicator from the latest transcript row"
    );
    assert!(
        rows[indicator - 1].trim().is_empty(),
        "the working indicator has breathing room above it"
    );
    assert!(
        rows[indicator + 1].trim().is_empty(),
        "layout's transcript margin follows the indicator"
    );
    assert!(
        !rows.join("\n").contains("active"),
        "the composer footer no longer carries an active status"
    );
}

#[test]
fn working_indicator_shimmers_only_its_state_label() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Keep the transcript visible",
        workspace.path(),
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot.turns[0].status = TurnStatus::Active;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach working session");

    let before = rendered_application_buffer(&application, 100, 16);
    let (label_x, label_y) = text_position(&before, "Working");
    let (metadata_x, metadata_y) = text_position(&before, "Esc to interrupt");
    let label_before = (0.."Working".len())
        .map(|offset| {
            before
                .cell((label_x + offset as u16, label_y))
                .unwrap()
                .style()
        })
        .collect::<Vec<_>>();
    let metadata_before = before.cell((metadata_x, metadata_y)).unwrap().style();

    for _ in 0..10 {
        application
            .handle_event(ApplicationEvent::SpinnerTick)
            .expect("advance presentation animation");
    }
    let after = rendered_application_buffer(&application, 100, 16);
    let label_after = (0.."Working".len())
        .map(|offset| {
            after
                .cell((label_x + offset as u16, label_y))
                .unwrap()
                .style()
        })
        .collect::<Vec<_>>();
    assert_ne!(
        label_after, label_before,
        "the state label advances its shimmer"
    );
    assert_eq!(
        after.cell((metadata_x, metadata_y)).unwrap().style(),
        metadata_before,
        "elapsed time and interrupt guidance remain visually stable"
    );
}

#[test]
fn a_terminal_without_truecolor_uses_the_modifier_shimmer() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Keep the transcript visible",
        workspace.path(),
    );
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot.turns[0].status = TurnStatus::Active;
    let mut application =
        connected_application_with_terminal_facts(workspace.path(), TerminalFacts::unprobed(false));
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach working session");

    let opening = rendered_application_buffer(&application, 100, 16);
    let (label_x, label_y) = text_position(&opening, "Working");
    let opening_styles = (0.."Working".len())
        .map(|offset| {
            opening
                .cell((label_x + offset as u16, label_y))
                .unwrap()
                .style()
        })
        .collect::<Vec<_>>();
    assert!(opening_styles.iter().all(|style| {
        style.fg == Some(PANDA.text) && style.add_modifier.contains(ratatui::style::Modifier::DIM)
    }));

    for _ in 0..10 {
        application
            .handle_event(ApplicationEvent::SpinnerTick)
            .expect("advance presentation animation");
    }
    let sweeping = rendered_application_buffer(&application, 100, 16);
    let sweeping_styles = (0.."Working".len())
        .map(|offset| {
            sweeping
                .cell((label_x + offset as u16, label_y))
                .unwrap()
                .style()
        })
        .collect::<Vec<_>>();
    assert!(
        sweeping_styles
            .iter()
            .all(|style| style.fg == Some(PANDA.text))
    );
    assert!(
        sweeping_styles
            .iter()
            .any(|style| style.add_modifier.contains(ratatui::style::Modifier::BOLD))
    );
    assert!(
        sweeping_styles
            .iter()
            .any(|style| style.add_modifier.contains(ratatui::style::Modifier::DIM))
    );

    application.set_terminal_facts(TerminalFacts::unprobed(true));
    let truecolor = rendered_application_buffer(&application, 100, 16);
    assert!((0.."Working".len()).all(|offset| {
        matches!(
            truecolor
                .cell((label_x + offset as u16, label_y))
                .unwrap()
                .fg,
            ratatui::style::Color::Rgb(..)
        )
    }));
}

#[test]
fn working_indicator_end_truncates_without_wrapping_on_a_narrow_terminal() {
    let workspace = workspace_dir();
    let mut snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Keep the transcript visible",
        workspace.path(),
    );
    snapshot.session.status = SessionStatus::Idle;
    snapshot.session.working_since = Some(SessionTimestamp::now());
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a session waiting for subagents");

    let rows = rendered_application_rows_at(&application, 28, 14);
    let indicator_rows = rows
        .iter()
        .filter(|row| row.contains("Waiting for subagents"))
        .collect::<Vec<_>>();
    assert_eq!(
        indicator_rows.len(),
        1,
        "the working indicator remains exactly one row: {rows:?}"
    );
    assert!(
        indicator_rows[0].contains('…'),
        "metadata end-truncates inside the content column: {rows:?}"
    );
    assert!(
        !rows.join("\n").contains("to interrupt"),
        "truncated metadata does not wrap onto a second row: {rows:?}"
    );
}

#[test]
fn working_indicator_scrolls_away_with_the_transcript_tail() {
    let workspace = workspace_dir();
    let mut snapshot = navigable_session_snapshot(SessionId::new(), workspace.path(), 20);
    snapshot.session.status = SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp::now());
    snapshot
        .turns
        .last_mut()
        .expect("fixture has a turn")
        .status = TurnStatus::Active;
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .expect("attach a long working session");

    let following = rendered_application_rows_at(&application, 60, 14).join("\n");
    assert!(following.contains("Working ("));
    assert!(!following.contains("Latest ↓"));

    application
        .handle_event(ApplicationEvent::Command(CommandId::ScrollTranscriptPageUp))
        .expect("move into transcript history");
    let history = rendered_application_rows_at(&application, 60, 14).join("\n");
    assert!(history.contains("Latest ↓"));
    assert!(
        !history.contains("Working ("),
        "the transient indicator belongs to the transcript tail: {history}"
    );
}

#[test]
fn session_shell_degrades_metadata_before_transcript_or_composer_content() {
    let workspace = workspace_dir();
    let mut active_snapshot = failed_session_snapshot(
        SessionId::new(),
        PromptId::new(),
        "Keep the transcript visible",
        workspace.path(),
    );
    active_snapshot.session.status = SessionStatus::Active;
    active_snapshot.session.working_since = Some(SessionTimestamp::now());
    active_snapshot.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("openai"),
        model: ModelId::new("gpt-5"),
        options: Vec::new(),
    });
    active_snapshot.turns[0].status = TurnStatus::Active;
    let activity_id = active_snapshot.activities[0].id();
    active_snapshot.activities[0] = Activity::Status {
        id: activity_id,
        turn_id: active_snapshot.turns[0].id,
        text: "Working".to_owned(),
    };

    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(active_snapshot.clone()))
        .expect("attach active session");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Keep the draft visible".to_owned(),
        )))
        .expect("type a session draft");

    let wide = rendered_application_rows_at(&application, 100, 16).join("\n");
    for content in [
        workspace
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .as_ref(),
        "Keep the transcript visible",
        "Keep the draft visible",
        "Working (",
        "Esc to interrupt",
        "openai · gpt-5",
    ] {
        assert!(
            wide.contains(content),
            "wide session frame omitted {content:?}"
        );
    }
    assert!(
        !wide.contains("Workspace ") && !wide.contains("Shaman"),
        "{wide}"
    );

    let narrow = rendered_application_rows_at(&application, 43, 10).join("\n");
    for core in ["Keep the draft visible", "Working (", "Esc to interrupt"] {
        assert!(
            narrow.contains(core),
            "narrow session frame omitted {core:?}"
        );
    }
    for secondary in ["Workspace", "openai", "Enter submit"] {
        assert!(
            !narrow.contains(secondary),
            "narrow session frame retained secondary metadata {secondary:?}"
        );
    }

    let short = rendered_application_rows_at(&application, 100, 6).join("\n");
    assert!(!short.contains("Shaman"));
    assert!(!short.contains("Workspace"));
    assert!(short.contains("Working"));
    assert!(short.contains("Keep the draft visible"));
    assert!(short.contains("Working ("));
    assert!(
        !short.contains("Connected"),
        "an open session's footer carries no connection status: {short}"
    );

    let mut idle = Application::new(workspace.path(), Default::default());
    let mut idle_snapshot = active_snapshot;
    idle_snapshot.session.status = SessionStatus::Idle;
    idle_snapshot.session.working_since = None;
    idle_snapshot.session.agent_selection = None;
    idle.handle_event(ApplicationEvent::SessionAttached(idle_snapshot))
        .expect("attach unavailable-agent session");
    let idle_frame = rendered_application_rows_at(&idle, 80, 12).join("\n");
    assert!(idle_frame.contains("Agent unavailable"));
    assert!(!idle_frame.contains("Working ("));
    assert!(!idle_frame.contains("Esc to interrupt"));
    assert!(!idle_frame.contains("Provider"));
    assert!(!idle_frame.contains("Model"));

    let too_small = rendered_application_rows_at(&application, 24, 4).join("\n");
    assert!(too_small.contains("Terminal too small"));
    assert!(!too_small.contains("Keep the transcript visible"));
    assert!(!too_small.contains("Keep the draft visible"));
}

#[test]
fn recovering_view_retains_the_landing_composer_and_last_server_identity() {
    let instance_id =
        Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002").expect("parse fixture instance ID");
    let mut state = connected_state(instance_id, 42_424);

    state
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            RecoveryStatus {
                attempt: 2,
                retry_in: Duration::from_millis(500),
                unreachable: None,
            },
        )))
        .expect("begin recovery");

    // A loss inside its grace is held back from the frame everywhere, the
    // status line included: a momentary drop must not flicker across it.
    let inside_grace = rendered_state_rows(&state).join("\n");
    assert!(!inside_grace.contains("Recovering"), "{inside_grace}");

    state
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(
            shaman_protocol::Origin::Local,
        ))
        .expect("elapse the grace period");
    let screen = rendered_state_rows(&state).join("\n");

    assert!(!screen.contains("▀█▙▟█▙▟█▀"));
    assert!(screen.contains("Recovering"));
    assert!(screen.contains("pid 42424"));
}

#[test]
fn palette_yields_ctrl_c_to_the_reconnect_overlay() {
    use super::support::{grace_elapses, invoke};
    use shaman_protocol::Origin;
    use shaman_tui::SemanticCommandId;
    let workspace = workspace_dir();
    let mut app = connected_application(workspace.path());
    invoke(&mut app, SemanticCommandId::CommandPaletteOpen);
    assert!(
        rendered_application_rows(&app)
            .join("\n")
            .contains("Command palette")
    );
    app.handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
        RecoveryStatus {
            attempt: 1,
            retry_in: Duration::from_millis(50),
            unreachable: None,
        },
    )))
    .unwrap();
    grace_elapses(&mut app, Origin::Local);
    assert!(
        rendered_application_rows(&app)
            .join("\n")
            .contains("Reconnecting to Shaman")
    );
    let quit = app
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))
        .unwrap();
    assert_eq!(quit, ApplicationTransition::Exit);
}

#[test]
fn reconnect_overlay_waits_for_the_grace_period_and_blocks_composer_input() {
    let workspace = workspace_dir();
    let instance_id = fixture_instance_id();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::SessionAttached(failed_session_snapshot(
            SessionId::new(),
            PromptId::new(),
            "Keep the session visible",
            workspace.path(),
        )))
        .expect("attach session");
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            "Preserve this draft".to_owned(),
        )))
        .expect("type session draft");

    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            },
        )))
        .expect("begin recovery");
    let brief = rendered_application_rows_at(&application, 80, 15).join("\n");
    assert!(
        !brief.contains("Recovering"),
        "the grace holds the loss back: {brief}"
    );
    assert!(brief.contains("Keep the session visible"));
    assert!(brief.contains("Preserve this draft"));
    assert!(!brief.contains("Reconnecting to Shaman"));
    assert!(!brief.contains("Your session will resume automatically"));

    application
        .handle_event(ApplicationEvent::ReconnectGraceElapsed(
            shaman_protocol::Origin::Local,
        ))
        .expect("show delayed reconnect overlay");
    let prolonged = rendered_application_rows_at(&application, 80, 15).join("\n");
    assert!(prolonged.contains("Reconnecting to Shaman"));
    assert!(prolonged.contains("Your session will resume automatically"));
    application
        .handle_event(ApplicationEvent::Command(CommandId::InsertText(
            " must stay blocked".to_owned(),
        )))
        .expect("reconnect mode owns composer input");

    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(instance_id, 42_424),
        )))
        .expect("reconnect to surviving server");
    let recovered = rendered_application_rows_at(&application, 80, 15).join("\n");
    assert!(!recovered.contains("Reconnecting to Shaman"));
    assert!(recovered.contains("Keep the session visible"));
    assert!(recovered.contains("Preserve this draft"));
    assert!(!recovered.contains("must stay blocked"));
}

#[test]
fn recovered_view_switches_identity_on_the_confirmed_connection() {
    let previous_instance_id = Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002")
        .expect("parse previous instance ID");
    let recovered_instance_id = Uuid::parse_str("a4cc72ad-5507-4d4f-89f4-a3f7f1119d41")
        .expect("parse recovered instance ID");
    let mut state = connected_state(previous_instance_id, 42_424);
    state
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Recovering(
            RecoveryStatus {
                attempt: 1,
                retry_in: Duration::ZERO,
                unreachable: None,
            },
        )))
        .expect("begin recovery");
    state
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(recovered_instance_id, 84_848),
        )))
        .expect("finish recovery");

    let recovered = rendered_state_rows(&state).join("\n");
    assert!(recovered.contains("Connected"));
    assert!(recovered.contains("pid 84848"));
    assert!(recovered.contains("a4cc72ad"));
}

#[test]
fn manual_stop_view_retains_the_landing_screen_and_last_server_identity() {
    let instance_id =
        Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002").expect("parse fixture instance ID");
    let mut state = connected_state(instance_id, 42_424);

    state
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ServerShutdown(
            ServerShutdown {
                instance_id,
                reason: ShutdownReason::Manual,
            },
        )))
        .expect("stop server");

    let screen = rendered_state_rows(&state).join("\n");
    assert!(!screen.contains("▀█▙▟█▙▟█▀"));
    assert!(screen.contains("Shared server stopped intentionally"));
    assert!(screen.contains("pid 42424"));
    assert!(screen.contains("c2f03bd2"));
}

#[test]
fn ended_session_subscription_requests_a_fresh_snapshot_for_reconciliation() {
    let workspace = workspace_dir();
    let mut application = Application::new(workspace.path(), Default::default());
    let (session_id, _) = enter_session(&mut application, workspace.path());

    assert_eq!(
        application
            .handle_event(ApplicationEvent::SessionSubscriptionEnded)
            .expect("handle ended session subscription"),
        ApplicationTransition::SubscribeSession(shaman_protocol::SessionReference::new(
            shaman_protocol::Origin::Local,
            session_id,
        ))
    );
}
