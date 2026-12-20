use std::collections::HashSet;
use std::time::Duration;

use shaman_protocol::Outlook;

use super::*;
use crate::{
    client::{AvailabilityContext, PaneVisibility},
    commands::{CommandGroup, SemanticCommandId, listed_commands, tui_slash_commands},
    entrance::{ClientEvent, ReaderAct},
    events::{ManagedEvent, RecoveryStatus},
    fixtures::{act, apply, model, moment, open_on, snapshot},
};

fn desktop_model() -> ClientModel {
    model()
}

fn open_session_model() -> ClientModel {
    open_on(&snapshot())
}

fn desktop_ctx() -> AvailabilityContext<'static> {
    AvailabilityContext::for_desktop()
}

fn panes_open() -> PaneVisibility {
    PaneVisibility {
        sidebar_shown: true,
        aside_shown: true,
    }
}

#[test]
fn empty_query_lists_all_five_groups_in_order_excluding_palette_itself_and_tui_commands() {
    let model = desktop_model();
    let rows = model.palette_rows("", &desktop_ctx(), panes_open());

    let headers: Vec<CommandGroup> = rows
        .iter()
        .filter_map(|row| match row {
            PaletteRow::Header(group) => Some(*group),
            PaletteRow::Command(_) => None,
        })
        .collect();
    assert_eq!(headers, CommandGroup::ALL);

    let ids: Vec<SemanticCommandId> = rows
        .iter()
        .filter_map(|row| match row {
            PaletteRow::Command(cmd) => Some(cmd.id),
            PaletteRow::Header(_) => None,
        })
        .collect();
    let expected: Vec<SemanticCommandId> = listed_commands()
        .filter(|cmd| {
            cmd.id != SemanticCommandId::CommandPaletteOpen
                && cmd.offered_to_on(shaman_protocol::ClientKind::Desktop, desktop_ctx().platform)
        })
        .map(|cmd| cmd.id)
        .collect();
    assert_eq!(ids, expected);
    assert!(
        !ids.contains(&SemanticCommandId::CommandPaletteOpen),
        "the palette never lists itself"
    );

    // No TUI-only commands appear when nothing is typed.
    let tui_ids: HashSet<SemanticCommandId> = tui_slash_commands().map(|c| c.id).collect();
    for row in &rows {
        if let PaletteRow::Command(cmd) = row {
            assert!(!cmd.tui_only);
            assert!(!tui_ids.contains(&cmd.id));
        }
    }

    // Dimmed commands stay in their group's natural order rather than sinking.
    let session_settle_pos = rows
        .iter()
        .position(
            |r| matches!(r, PaletteRow::Command(c) if c.id == SemanticCommandId::SessionSettle),
        )
        .unwrap();
    let session_list_pos = rows
        .iter()
        .position(|r| matches!(r, PaletteRow::Command(c) if c.id == SemanticCommandId::SessionList))
        .unwrap();
    let workspace_header_pos = rows
        .iter()
        .position(|r| matches!(r, PaletteRow::Header(CommandGroup::Workspace)))
        .unwrap();
    assert!(session_list_pos < session_settle_pos);
    assert!(session_settle_pos < workspace_header_pos);
    match &rows[session_settle_pos] {
        PaletteRow::Command(cmd) => {
            assert!(cmd.is_dimmed());
            assert_eq!(cmd.reason(), Some("Open a session to settle it"));
        }
        _ => unreachable!(),
    }

    // Whitespace-only query behaves identically to an empty query.
    assert_eq!(
        model.palette_rows("   ", &desktop_ctx(), panes_open()),
        rows
    );
}

#[test]
fn query_omits_headers_and_orders_enabled_then_dimmed_then_tui_commands() {
    let model = desktop_model();

    // Query "s" matches enabled listed commands, dimmed listed commands, and TUI commands (e.g. /serve, Show metrics).
    let rows = model.palette_rows("s", &desktop_ctx(), panes_open());
    assert!(
        rows.iter().all(|row| matches!(row, PaletteRow::Command(_))),
        "non-empty query has no group headers"
    );

    let tiers: Vec<u8> = rows
        .iter()
        .map(|row| match row {
            PaletteRow::Command(cmd) if cmd.tui_only => 2,
            PaletteRow::Command(cmd) if cmd.is_dimmed() => 1,
            PaletteRow::Command(_) => 0,
            PaletteRow::Header(_) => unreachable!(),
        })
        .collect();
    assert!(
        tiers.contains(&0) && tiers.contains(&1) && tiers.contains(&2),
        "expected enabled, dimmed, and TUI rows in tiers: {tiers:?}"
    );
    assert!(
        tiers.windows(2).all(|w| w[0] <= w[1]),
        "rows must stand in tier order (enabled, then dimmed, then TUI): {tiers:?}"
    );
}

#[test]
fn matches_title_slash_name_and_aliases_including_mv_and_model_aliases() {
    let model = open_session_model();

    let mv = model.palette_rows("mv", &desktop_ctx(), panes_open());
    let first_mv = match mv.first() {
        Some(PaletteRow::Command(cmd)) => cmd,
        other => panic!("expected Move session first for 'mv', got {other:?}"),
    };
    assert_eq!(first_mv.id, SemanticCommandId::SessionMove);
    assert_eq!(first_mv.title, "Move session");

    // Leading slash also matches slash names and aliases.
    let slash_mv = model.palette_rows("/mv", &desktop_ctx(), panes_open());
    assert!(matches!(
        slash_mv.first(),
        Some(PaletteRow::Command(cmd)) if cmd.id == SemanticCommandId::SessionMove
    ));

    // "model", "options", "posture", "approvals", "variants" all find Choose model and posture.
    for query in ["model", "options", "posture", "approvals", "variants"] {
        let rows = model.palette_rows(query, &desktop_ctx(), panes_open());
        assert!(
            rows.iter().any(|row| matches!(
                row,
                PaletteRow::Command(cmd)
                    if cmd.id == SemanticCommandId::ModelList
                        && cmd.title == "Choose model and posture"
            )),
            "query {query:?} should find Choose model and posture"
        );
    }

    // "unsettle" finds Settle session even when currently showing "Settle session".
    let unsettle = model.palette_rows("unsettle", &desktop_ctx(), panes_open());
    assert!(matches!(
        unsettle.first(),
        Some(PaletteRow::Command(cmd)) if cmd.id == SemanticCommandId::SessionSettle
    ));

    // "approval" and "questions" both find Open the pending intervention.
    for query in ["approval", "questions", "questionnaire"] {
        let rows = model.palette_rows(query, &desktop_ctx(), panes_open());
        assert!(
            rows.iter().any(|row| matches!(
                row,
                PaletteRow::Command(cmd) if cmd.id == SemanticCommandId::ApprovalOpen
            )),
            "query {query:?} should find Open the pending intervention"
        );
    }

    // "palette" never lists CommandPaletteOpen.
    let palette_rows = model.palette_rows("palette", &desktop_ctx(), panes_open());
    assert!(
        !palette_rows.iter().any(|row| matches!(
            row,
            PaletteRow::Command(cmd) if cmd.id == SemanticCommandId::CommandPaletteOpen
        )),
        "CommandPaletteOpen is never listed even on a query"
    );
}

#[test]
fn desktop_shows_terminal_commands_only_on_a_match_last_and_dimmed() {
    let model = desktop_model();

    let expected = [
        ("connect", SemanticCommandId::ConnectOpen),
        ("pair", SemanticCommandId::PairOpen),
        ("serve", SemanticCommandId::ServeOpen),
        ("relay", SemanticCommandId::RelayOpen),
        ("themes", SemanticCommandId::ThemeList),
    ];

    // MetricsShow is now a first-class enabled desktop command.
    let metrics_rows = model.palette_rows("metrics", &desktop_ctx(), panes_open());
    let metrics_cmd = metrics_rows
        .iter()
        .find_map(|row| match row {
            PaletteRow::Command(cmd) if cmd.id == SemanticCommandId::MetricsShow => Some(cmd),
            _ => None,
        })
        .expect("query \"metrics\" finds MetricsShow");
    assert!(!metrics_cmd.tui_only);
    assert!(!metrics_cmd.is_dimmed());

    for (query, expected_id) in expected {
        let rows = model.palette_rows(query, &desktop_ctx(), panes_open());
        let found = rows.iter().find_map(|row| match row {
            PaletteRow::Command(cmd) if cmd.id == expected_id => Some(cmd),
            _ => None,
        });
        let cmd = found.unwrap_or_else(|| panic!("query {query:?} should find {expected_id:?}"));
        assert!(cmd.tui_only, "{expected_id:?} must be marked tui_only");
        assert!(cmd.is_dimmed(), "{expected_id:?} must be dimmed");
        assert!(
            cmd.reason()
                .is_some_and(|r| r.contains("isn't in the desktop app yet")),
            "{expected_id:?} reason: {:?}",
            cmd.reason()
        );
        // Every non-TUI match precedes every TUI match.
        let first_tui = rows
            .iter()
            .position(|r| matches!(r, PaletteRow::Command(c) if c.tui_only))
            .unwrap();
        assert!(
            rows[first_tui..]
                .iter()
                .all(|r| matches!(r, PaletteRow::Command(c) if c.tui_only)),
            "TUI commands must appear last for query {query:?}"
        );
    }
}

#[test]
fn selection_passes_over_headers_and_reaches_dimmed_rows() {
    let mut model = desktop_model();
    let rows = model.palette_rows("", &desktop_ctx(), panes_open());
    assert!(matches!(
        rows.first(),
        Some(PaletteRow::Header(CommandGroup::Session))
    ));

    // Initial active command is the first command row (SessionNew), skipping the Session header.
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::SessionNew)
    );

    // Stepping down reaches dimmed SessionSettle without skipping it.
    model.move_palette_selection(&rows, 3);
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::SessionSettle)
    );

    // Stepping past the end of Session passes straight over the Workspace header onto WorkspaceList.
    let sessions = rows
        .iter()
        .skip(1)
        .take_while(|row| matches!(row, PaletteRow::Command(_)))
        .count();
    model.move_palette_selection(&rows, isize::try_from(sessions).unwrap() - 3);
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::WorkspaceList)
    );

    // Stepping up from WorkspaceList passes back over the Workspace header onto SubagentBrowse.
    model.move_palette_selection(&rows, -1);
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::SubagentBrowse)
    );

    // Wrapping up from the first command lands on the last command (ApplicationExit).
    model.command_palette_mut().open();
    model.move_palette_selection(&rows, -1);
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::ApplicationExit)
    );

    // Paging clamps at the ends without wrapping.
    model.page_palette_selection(&rows, -100);
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::SessionNew)
    );
    model.page_palette_selection(&rows, 100);
    assert_eq!(
        model.active_palette_command(&rows),
        Some(SemanticCommandId::ApplicationExit)
    );
}

#[test]
fn toggle_titles_and_unreachable_remote_availability_reflect_live_state() {
    let mut model = open_session_model();
    let hidden = PaneVisibility {
        sidebar_shown: false,
        aside_shown: false,
    };
    let rows = model.palette_rows("sidebar", &desktop_ctx(), hidden);
    assert!(rows.iter().any(|r| matches!(
        r,
        PaletteRow::Command(c)
            if c.id == SemanticCommandId::SidebarToggle && c.title == "Show sidebar"
    )));

    let shown = PaneVisibility {
        sidebar_shown: true,
        aside_shown: true,
    };
    let rows = model.palette_rows("sidebar", &desktop_ctx(), shown);
    assert!(rows.iter().any(|r| matches!(
        r,
        PaletteRow::Command(c)
            if c.id == SemanticCommandId::SidebarToggle && c.title == "Hide sidebar"
    )));

    // Turn toward an unreachable Remote: Origin-reaching commands become dimmed.
    let studio = Outlook::Remote("studio".to_owned());
    act(&mut model, ReaderAct::TurnOutlook(studio.clone()));
    apply(
        &mut model,
        ClientEvent::Catalog {
            origin: studio,
            event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 2,
                retry_in: Duration::from_millis(5),
                unreachable: None,
            })),
            moment: moment(),
        },
    );
    let rows = model.palette_rows("workspace", &desktop_ctx(), shown);
    let ws = rows.iter().find_map(|r| match r {
        PaletteRow::Command(c) if c.id == SemanticCommandId::WorkspaceList => Some(c),
        _ => None,
    });
    let ws = ws.expect("WorkspaceList matched");
    assert!(ws.is_dimmed());
    assert!(
        ws.reason().is_some_and(|r| r.contains("studio")),
        "unreachable remote reason: {:?}",
        ws.reason()
    );
}

#[test]
fn update_describes_itself_in_the_palette_as_the_updater_stands() {
    use shaman_protocol::update::{
        InstallKind, ReleaseSummary, ReleaseTrack, UpdateEligibility, UpdateSnapshot, UpdateState,
    };
    let mut model = desktop_model();
    let ctx = AvailabilityContext {
        client: shaman_protocol::ClientKind::Tui,
        ..desktop_ctx()
    };
    let described = |model: &ClientModel| {
        model
            .palette_rows("update", &ctx, panes_open())
            .into_iter()
            .find_map(|row| match row {
                PaletteRow::Command(command) if command.id == SemanticCommandId::UpdateOpen => {
                    Some(command.description.into_owned())
                }
                _ => None,
            })
            .expect("the palette offers /update")
    };
    assert_eq!(described(&model), "Review and install Shaman updates");
    model.update_mut().hear(UpdateSnapshot {
        current_version: "0.5.3".to_owned(),
        track: ReleaseTrack::Stable,
        install_kind: InstallKind::Bare,
        install_path: std::path::PathBuf::from("shaman"),
        eligibility: UpdateEligibility::Eligible,
        snoozed_version: None,
        state: UpdateState::Available {
            release: ReleaseSummary {
                version: "0.6.0".to_owned(),
                tag: "v0.6.0".to_owned(),
                published_at: None,
                release_url: "https://example.invalid".to_owned(),
            },
            manual_only: None,
        },
        rollback_notice: None,
    });
    assert_eq!(described(&model), "Download & install Shaman v0.6.0");
}

#[test]
fn wsl_command_appears_in_app_group_on_windows_and_is_completely_hidden_on_macos_and_linux() {
    use crate::chord::Platform;

    let model = desktop_model();
    let win_ctx = AvailabilityContext::for_desktop().with_platform(Platform::Windows);
    let mac_ctx = AvailabilityContext::for_desktop().with_platform(Platform::MacOs);
    let linux_ctx = AvailabilityContext::for_desktop().with_platform(Platform::Linux);

    let win_empty = model.palette_rows("", &win_ctx, panes_open());
    let app_header_pos = win_empty
        .iter()
        .position(|row| matches!(row, PaletteRow::Header(CommandGroup::App)))
        .expect("App header present");
    let wsl_pos = win_empty
        .iter()
        .position(
            |row| matches!(row, PaletteRow::Command(cmd) if cmd.id == SemanticCommandId::WslOpen),
        )
        .expect("WslOpen listed on Windows");
    assert!(
        wsl_pos > app_header_pos,
        "WslOpen sits in CommandGroup::App"
    );
    match &win_empty[wsl_pos] {
        PaletteRow::Command(cmd) => assert!(!cmd.is_dimmed(), "WslOpen is available on Windows"),
        _ => unreachable!(),
    }

    let win_search = model.palette_rows("wsl", &win_ctx, panes_open());
    assert!(
        win_search.iter().any(
            |row| matches!(row, PaletteRow::Command(cmd) if cmd.id == SemanticCommandId::WslOpen)
        ),
        "searching 'wsl' on Windows finds WslOpen"
    );

    for (name, ctx) in [("macOS", mac_ctx), ("Linux", linux_ctx)] {
        for query in ["", "wsl", "/wsl", "distro", "ubuntu"] {
            let rows = model.palette_rows(query, &ctx, panes_open());
            assert!(
                !rows.iter().any(
                    |row| matches!(row, PaletteRow::Command(cmd) if cmd.id == SemanticCommandId::WslOpen)
                ),
                "WslOpen must be completely hidden (never dimmed) on {name} for query {query:?}"
            );
        }
    }
}

#[test]
fn terminal_palette_lists_its_own_commands_and_finds_desktop_commands_only_on_search() {
    use SemanticCommandId::*;
    let model = model();
    let ctx = AvailabilityContext::for_tui();
    let rows = model.palette_rows("", &ctx, panes_open());
    let mut group = None;
    let mut found = HashSet::new();
    for row in rows {
        match row {
            PaletteRow::Header(header) => group = Some(header),
            PaletteRow::Command(cmd) => {
                assert!(found.insert(cmd.id));
                match cmd.id {
                    ThemeList => assert_eq!(group, Some(CommandGroup::View)),
                    ConnectOpen | PairOpen | ServeOpen | RelayOpen => {
                        assert_eq!(group, Some(CommandGroup::App))
                    }
                    ModelOptions | ApprovalPostureOpen => {
                        assert_eq!(group, Some(CommandGroup::Agent))
                    }
                    QuestionnaireOpen | VisualSaveHtml => {
                        assert_eq!(group, Some(CommandGroup::Session))
                    }
                    CommandPaletteOpen | ServerRestart | SessionUnsettle => panic!("{:?}", cmd.id),
                    _ => {}
                }
            }
        }
    }
    for id in [
        ThemeList,
        ConnectOpen,
        PairOpen,
        ServeOpen,
        RelayOpen,
        ModelOptions,
        ApprovalPostureOpen,
        QuestionnaireOpen,
        VisualSaveHtml,
    ] {
        assert!(found.contains(&id), "{id:?}");
    }
    let hits = model.palette_rows("restart server", &ctx, panes_open());
    assert!(
        matches!(hits.last(),Some(PaletteRow::Command(cmd)) if cmd.id == ServerRestart && cmd.is_dimmed())
    );
}
