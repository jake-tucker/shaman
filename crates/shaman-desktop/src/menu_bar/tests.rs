use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::Runtime;
use shaman_client_model::commands::{CommandGroup, SemanticCommandId, listed_commands};
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_protocol::{
    ActivityStatus, ApprovalSubject, Origin, Prompt, PromptDelivery, PromptId, PromptOrder,
    PromptStatus, RemoteStatus, SessionReference, SessionSnapshot, SubagentTreeRevision,
    SubagentTreeSnapshot, TurnStatus,
};

use super::*;
use crate::fixtures;
use crate::layout::{self, OPENING_SIZE};
use crate::os::{MenuBar, Recorded};
use crate::platform::Platform;
use crate::testing::{Opened, Opening, hand, pose, running};
use crate::window::Window;

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

fn open_mac_window() -> Opened {
    Opening::new()
        .opened_as(layout::opening(None, Platform::Mac))
        .open()
}

fn attached_mac_window() -> (Runtime<Window>, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = open_mac_window();
    let _replies = running(&mut rt);
    rt.update(|w, _| {
        w.sidebar.clock = crate::sessions::Clock::Held(Rc::new(Cell::new(crate::testing::NOW)));
    });
    rt.frame(0.0);
    settled(&mut rt);
    (rt, recorded)
}

fn open_session(rt: &mut Runtime<Window>, snapshot: SessionSnapshot) -> SessionReference {
    let reference = SessionReference::new(Origin::Local, snapshot.session.id);
    let r = reference.clone();
    rt.update(move |w, _| w.open_session(r));
    rt.frame(0.0);
    hand(
        rt,
        shaman_client_runtime::RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    rt.frame(0.0);
    reference
}

fn latest_menu(recorded: &Recorded) -> Vec<MenuEntry> {
    recorded
        .menus
        .borrow()
        .last()
        .cloned()
        .expect("at least one menu bar snapshot sent")
}

fn items_in(entries: &[MenuEntry], location: MenuLocation) -> Vec<&MenuItemSpec> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(spec) if spec.location == location => Some(spec),
            _ => None,
        })
        .collect()
}

fn find_item(entries: &[MenuEntry], id: SemanticCommandId) -> &MenuItemSpec {
    entries
        .iter()
        .find_map(|entry| match entry {
            MenuEntry::Item(spec) if spec.id == id => Some(spec),
            _ => None,
        })
        .unwrap_or_else(|| panic!("menu bar missing {id:?}"))
}

#[test]
fn top_level_menus_and_shaman_and_view_layout_match_e11() {
    let (_rt, recorded) = attached_mac_window();
    let entries = latest_menu(&recorded);

    // First-seen menu order dictates Rune's top-level placement between standard Edit and Window:
    // Shaman (App) · [Edit] · View · Session · Workspace · Agent · [Window], with no File and no Help.
    let mut locations = Vec::new();
    for entry in &entries {
        let location = match entry {
            MenuEntry::Separator(loc) => *loc,
            MenuEntry::Item(spec) => spec.location,
        };
        if !locations.contains(&location) {
            locations.push(location);
        }
    }
    assert_eq!(
        locations,
        vec![
            MenuLocation::App,
            MenuLocation::Named("View"),
            MenuLocation::Named("Session"),
            MenuLocation::Named("Workspace"),
            MenuLocation::Named("Agent"),
        ]
    );
    assert!(
        !locations.contains(&MenuLocation::Named("File")),
        "no File menu"
    );
    assert!(
        !locations.contains(&MenuLocation::Named("Help")),
        "no Help menu"
    );
    assert!(
        !locations.contains(&MenuLocation::Named("Edit")),
        "Edit is Rune's own standard menu"
    );
    assert!(
        !locations.contains(&MenuLocation::Named("Window")),
        "Window is Rune's own standard menu"
    );

    // Shaman menu: separator after About, Settings… (⌘,), Software update…, Check for updates, Onboarding, separator,
    // Retry remote (⌘R), Restart server — above Rune's own Services, Hide, and Quit (and no duplicate Quit Shaman).
    let app_entries: Vec<&MenuEntry> = entries
        .iter()
        .filter(|entry| match entry {
            MenuEntry::Separator(loc) => *loc == MenuLocation::App,
            MenuEntry::Item(spec) => spec.location == MenuLocation::App,
        })
        .collect();
    assert_eq!(app_entries.len(), 16);
    for (item, title) in app_entries[9..].iter().zip([
        "Begin on machine…",
        "Manage remote access…",
        "Manage paired peers…",
        "Pair with a machine…",
        "Serving and invites…",
        "Invite a computer…",
        "Invite a phone…",
    ]) {
        assert!(
            matches!(item, MenuEntry::Item(spec) if spec.title == title),
            "{item:?}"
        );
    }
    assert_eq!(app_entries[0], &MenuEntry::Separator(MenuLocation::App));
    let settings = match app_entries[1] {
        MenuEntry::Item(spec) => spec,
        other => panic!("expected Settings… item, got {other:?}"),
    };
    assert_eq!(settings.id, SemanticCommandId::SettingsOpen);
    assert_eq!(settings.title, "Settings…");
    assert_eq!(
        settings.key_equivalent,
        Some(Shortcut::parse_on("cmd+comma", KeyPlatform::Mac).unwrap())
    );
    let software_update = match app_entries[2] {
        MenuEntry::Item(spec) => spec,
        other => panic!("expected Software update… item, got {other:?}"),
    };
    assert_eq!(software_update.id, SemanticCommandId::UpdateOpen);
    assert_eq!(software_update.title, "Software update…");
    assert_eq!(software_update.key_equivalent, None);
    let check = match app_entries[3] {
        MenuEntry::Item(spec) => spec,
        other => panic!("expected Check for updates item, got {other:?}"),
    };
    assert_eq!(check.id, SemanticCommandId::UpdateCheck);
    assert_eq!(check.title, "Check for updates");
    let MenuEntry::Item(relays) = app_entries[4] else {
        panic!("expected Relays… item")
    };
    assert_eq!(relays.id, SemanticCommandId::RelayOpen);
    assert_eq!(relays.title, "Relays…");
    let onboarding = match app_entries[5] {
        MenuEntry::Item(spec) => spec,
        other => panic!("expected Onboarding item, got {other:?}"),
    };
    assert_eq!(onboarding.id, SemanticCommandId::OnboardingOpen);
    assert_eq!(onboarding.title, "Onboarding");
    assert_eq!(onboarding.key_equivalent, None);
    assert_eq!(app_entries[6], &MenuEntry::Separator(MenuLocation::App));
    let retry = match app_entries[7] {
        MenuEntry::Item(spec) => spec,
        other => panic!("expected Retry remote item, got {other:?}"),
    };
    assert_eq!(retry.id, SemanticCommandId::RemoteRetry);
    assert_eq!(retry.title, "Retry remote");
    assert_eq!(
        retry.key_equivalent,
        Some(Shortcut::parse_on("cmd+r", KeyPlatform::Mac).unwrap())
    );
    let restart = match app_entries[8] {
        MenuEntry::Item(spec) => spec,
        other => panic!("expected Restart server item, got {other:?}"),
    };
    assert_eq!(restart.id, SemanticCommandId::ServerRestart);
    assert_eq!(restart.title, "Restart server");
    assert_eq!(restart.key_equivalent, None);
    assert!(
        !entries.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item(spec) if spec.id == SemanticCommandId::ApplicationExit
        )),
        "Quit Shaman is Rune's own Quit item, not a custom duplicate"
    );

    // View menu begins with "Command palette" (⇧⌘P), followed by View's listed commands in palette order.
    let view_items = items_in(&entries, MenuLocation::Named("View"));
    assert_eq!(view_items[0].id, SemanticCommandId::CommandPaletteOpen);
    assert_eq!(view_items[0].title, "Command palette");
    assert_eq!(
        view_items[0].key_equivalent,
        Some(Shortcut::parse_on("shift+cmd+p", KeyPlatform::Mac).unwrap())
    );

    // Every named menu holds its group's listed desktop commands in exact palette order.
    for (group, location) in [
        (CommandGroup::View, MenuLocation::Named("View")),
        (CommandGroup::Session, MenuLocation::Named("Session")),
        (CommandGroup::Workspace, MenuLocation::Named("Workspace")),
        (CommandGroup::Agent, MenuLocation::Named("Agent")),
    ] {
        let expected_ids: Vec<SemanticCommandId> = listed_commands()
            .filter(|cmd| cmd.group() == Some(group) && cmd.offered_to(ClientKind::Desktop))
            .map(|cmd| cmd.id)
            .collect();
        let actual_ids: Vec<SemanticCommandId> = items_in(&entries, location)
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(actual_ids, expected_ids, "order in {group:?} menu");
    }

    // Every key equivalent matches the catalog's macOS window chord.
    for entry in &entries {
        if let MenuEntry::Item(spec) = entry {
            let expected = shaman_client_model::commands::descriptor(spec.id)
                .window
                .and_then(|window_chord| window_chord.on(chord::Platform::MacOs))
                .map(mac_shortcut);
            assert_eq!(
                spec.key_equivalent, expected,
                "key equivalent for {:?}",
                spec.id
            );
        }
    }
}

#[test]
fn picker_items_end_in_ellipsis_and_no_item_carries_a_check_mark() {
    let (mut rt, recorded) = attached_mac_window();
    let entries = latest_menu(&recorded);

    let expected_ellipsis = [
        SemanticCommandId::RelayOpen,
        SemanticCommandId::ConnectOpen,
        SemanticCommandId::RemoteAccessOpen,
        SemanticCommandId::PeersOpen,
        SemanticCommandId::PairOpen,
        SemanticCommandId::ServeOpen,
        SemanticCommandId::InviteComputer,
        SemanticCommandId::ServeInvitePhone,
        SemanticCommandId::SettingsOpen,
        SemanticCommandId::UpdateOpen,
        SemanticCommandId::SessionRename,
        SemanticCommandId::SessionMove,
        SemanticCommandId::SessionDelete,
        SemanticCommandId::SessionContext,
        SemanticCommandId::LinksToggle,
        SemanticCommandId::LinkAdd,
        SemanticCommandId::WatchesOpen,
        SemanticCommandId::SubagentBrowse,
        SemanticCommandId::WorkspaceList,
        SemanticCommandId::WorkspaceBrowse,
        SemanticCommandId::WorktreeList,
        SemanticCommandId::GitActionsToggle,
        SemanticCommandId::GitCommitPushPullRequest,
        SemanticCommandId::GitCommitPush,
        SemanticCommandId::GitCommit,
        SemanticCommandId::GitPush,
        SemanticCommandId::GitPullRequest,
        SemanticCommandId::PullRequestCheckout,
        SemanticCommandId::ModelList,
    ];

    for entry in &entries {
        if let MenuEntry::Item(spec) = entry {
            let should_have_ellipsis = expected_ellipsis.contains(&spec.id);
            assert_eq!(
                spec.title.ends_with('…'),
                should_have_ellipsis,
                "{:?} title {:?} ellipsis mismatch",
                spec.id,
                spec.title
            );
            assert!(
                !spec.title.ends_with("..."),
                "{:?} must use horizontal ellipsis, not three dots",
                spec.id
            );
            assert!(!spec.checked, "{:?} must never carry a check mark", spec.id);
        }
    }

    // Even after toggling sidebar, aside, settle, folds, and groups, titles change and no item is ever checked.
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Checkmark check");
    fixtures::worked(&mut snapshot);
    let reference = open_session(&mut rt, snapshot);
    rt.update(|w, tx| {
        w.toggle_sidebar(tx);
        w.toggle_aside(tx);
        w.settle_session(reference.clone(), true);
        let _ = w.run_command(SemanticCommandId::TranscriptFoldsToggle, tx);
        let _ = w.run_command(SemanticCommandId::TranscriptGroupsToggle, tx);
    });
    rt.frame(0.0);
    for entry in &latest_menu(&recorded) {
        if let MenuEntry::Item(spec) = entry {
            assert!(
                !spec.checked,
                "{:?} must remain unchecked after toggle",
                spec.id
            );
        }
    }
}

#[test]
fn every_app_item_is_keys_first_and_converts_to_rune_menu_items_cleanly() {
    let (_rt, recorded) = attached_mac_window();
    let entries = latest_menu(&recorded);

    let action_items: Vec<&MenuItemSpec> = entries
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(spec) => Some(spec),
            MenuEntry::Separator(_) => None,
        })
        .collect();
    assert!(!action_items.is_empty());
    for spec in &action_items {
        assert!(
            spec.keys_first,
            "{:?} ({:?}) must be marked keys_first so window hooks see its key first",
            spec.id, spec.title
        );
    }

    // Specifically verify ⌘O (Switch workspace…) is keys_first so a Questionnaire's ⌘O Omit hook sees it first.
    let switch_workspace = find_item(&entries, SemanticCommandId::WorkspaceList);
    assert_eq!(switch_workspace.title, "Switch workspace…");
    assert_eq!(
        switch_workspace.key_equivalent,
        Some(Shortcut::parse_on("cmd+o", KeyPlatform::Mac).unwrap())
    );
    assert!(switch_workspace.keys_first);

    // Every action item has a unique non-empty id, and converting to Rune's MenuItem succeeds on every platform.
    let mut ids = std::collections::HashSet::new();
    for spec in &action_items {
        assert!(!spec.id.as_str().trim().is_empty());
        assert!(
            ids.insert(spec.id.as_str()),
            "duplicate menu id {}",
            spec.id.as_str()
        );
    }
    let rune_items = to_rune_items(&entries);
    assert_eq!(rune_items.len(), entries.len());
}

#[test]
fn every_item_dims_in_whole_window_states_and_under_overlays_and_follows_availability_otherwise() {
    // Opening (whole-window state): every app item is dimmed.
    let Opened {
        mut rt, recorded, ..
    } = open_mac_window();
    let opening_menu = latest_menu(&recorded);
    for entry in &opening_menu {
        if let MenuEntry::Item(spec) = entry {
            assert!(!spec.enabled, "whole-window Opening must dim {:?}", spec.id);
        }
    }

    // Other whole-window scenes also dim every app item.
    for scene in [
        "start-failed",
        "stopped",
        "another-release-newer",
        "does-not-last-mac",
    ] {
        pose(&mut rt, scene);
        rt.update(|w, _| w.platform = Platform::Mac);
        rt.frame(0.0);
        for entry in &latest_menu(&recorded) {
            if let MenuEntry::Item(spec) = entry {
                assert!(!spec.enabled, "scene {scene} must dim {:?}", spec.id);
            }
        }
    }

    // Attached on Landing: each item matches model.command_availability.
    let (mut rt, recorded) = attached_mac_window();
    let landing_menu = latest_menu(&recorded);
    assert!(find_item(&landing_menu, SemanticCommandId::CommandPaletteOpen).enabled);
    assert!(find_item(&landing_menu, SemanticCommandId::SettingsOpen).enabled);
    assert!(find_item(&landing_menu, SemanticCommandId::ServerRestart).enabled);
    assert!(find_item(&landing_menu, SemanticCommandId::SessionNew).enabled);
    assert!(find_item(&landing_menu, SemanticCommandId::WorktreeList).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SessionSettle).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SessionRename).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SessionMove).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SessionDelete).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SessionCompact).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SessionContext).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::QueuedPromptsOpen).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::ApprovalOpen).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::SubagentBrowse).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::TranscriptFoldsToggle).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::TranscriptGroupsToggle).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::ComposerPasteExpand).enabled);
    assert!(!find_item(&landing_menu, SemanticCommandId::RemoteRetry).enabled);

    // Opening an idle Session enables Session commands and dims Choose worktree….
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Idle session");
    fixtures::worked(&mut snapshot);
    let _reference = open_session(&mut rt, snapshot);
    let idle_menu = latest_menu(&recorded);
    assert!(find_item(&idle_menu, SemanticCommandId::SessionSettle).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::SessionRename).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::SessionMove).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::SessionDelete).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::SessionCompact).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::SessionContext).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::TranscriptFoldsToggle).enabled);
    assert!(find_item(&idle_menu, SemanticCommandId::TranscriptGroupsToggle).enabled);
    assert!(!find_item(&idle_menu, SemanticCommandId::WorktreeList).enabled);

    // Every overlay or open menu standing over the window dims EVERY app item, and closing it restores them.
    let assert_all_dimmed = |recorded: &Recorded, label: &str| {
        for entry in &latest_menu(recorded) {
            if let MenuEntry::Item(spec) = entry {
                assert!(!spec.enabled, "{label} must dim {:?}", spec.id);
            }
        }
    };

    // 1. Command Palette open
    rt.update(|w, _| {
        assert!(w.open_palette());
    });
    rt.frame(0.0);
    assert_all_dimmed(&recorded, "Command Palette");
    rt.update(|w, tx| w.dismiss_palette(tx));
    rt.frame(0.0);
    assert!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::CommandPaletteOpen
        )
        .enabled
    );

    // 2. Workspace Picker open
    rt.update(|w, _| w.open_workspace_picker());
    rt.frame(0.0);
    assert_all_dimmed(&recorded, "Workspace Picker");
    rt.update(|w, _| w.close_pickers_and_focus_composer());
    rt.frame(0.0);
    assert!(find_item(&latest_menu(&recorded), SemanticCommandId::WorkspaceList).enabled);

    // 3. Restart server confirmation dialog open
    rt.update(|w, _| w.open_restart_dialog());
    rt.frame(0.0);
    assert_all_dimmed(&recorded, "Restart dialog");
    rt.update(|w, _| w.cancel_restart_dialog());
    rt.frame(0.0);
    assert!(find_item(&latest_menu(&recorded), SemanticCommandId::ServerRestart).enabled);

    // 4. Sidebar scope menu open
    rt.update(|w, tx| w.choose_sidebar_scope(tx));
    rt.frame(0.0);
    assert_all_dimmed(&recorded, "Sidebar scope menu");
    rt.update(|w, _| w.sidebar.choosing_scope = false);
    rt.frame(0.0);
    assert!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::SidebarScopeChoose
        )
        .enabled
    );

    // 5. Diff Sheet open
    let edit_session = fixtures::session();
    let mut edit_snapshot = fixtures::snapshot(&edit_session, "Diff session");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    edit_snapshot.turns.push(turn);
    let edit_id = fixtures::act(&mut edit_snapshot, fixtures::edit(turn_id, "src/lib.rs"));
    let _edit_ref = open_session(&mut rt, edit_snapshot);
    rt.update(move |w, _| {
        fixtures::deliver_edit_diff(w, edit_id, "src/lib.rs");
        let _ = w.apply(ClientEvent::Reader(ReaderAct::OpenDiffSheet(edit_id)));
    });
    rt.frame(0.0);
    assert_all_dimmed(&recorded, "Diff Sheet");
    rt.update(|w, _| w.close_diff_sheet());
    rt.frame(0.0);
    assert!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::CommandPaletteOpen
        )
        .enabled
    );

    // 6. Reconnect overlay open (local Server lost past 1-second grace)
    hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::Lifecycle(ManagedEvent::Recovering(RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::from_millis(5),
            unreachable: None,
        })),
    );
    hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::GraceElapsed(Origin::Local),
    );
    rt.frame(0.0);
    assert!(rt.state.reconnect_overlay_open());
    assert_all_dimmed(&recorded, "Reconnect overlay");

    // 7. Remaining overlay and menu scenes (Worktree Picker, Directory Browser, Sidebar row menu, Restarting).
    for scene in [
        "worktree-picker",
        "directory-browser",
        "sidebar-menu",
        "restarting",
    ] {
        let Opened {
            mut rt, recorded, ..
        } = open_mac_window();
        pose(&mut rt, scene);
        rt.update(|w, _| w.platform = Platform::Mac);
        rt.frame(0.0);
        assert_all_dimmed(&recorded, scene);
    }
}

#[test]
fn working_subagent_queued_approval_paste_and_unreachable_remote_availability_reflect_in_menu() {
    let (mut rt, recorded) = attached_mac_window();

    // Working Session with queued prompt, pending approval, and working subagent.
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Working session");
    let (turn_id, _) = fixtures::still_working(&mut snapshot);
    snapshot.prompts.push(Prompt {
        id: PromptId::new(),
        text: "queued follow-up".into(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(1),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    let _ = fixtures::pending_approval(
        &mut snapshot,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".into(),
            cwd: None,
            actions: Vec::new(),
        },
        None,
        Some("Run tests"),
    );
    let reference = open_session(&mut rt, snapshot);

    // Deliver working subagent tree beneath the open Session.
    let child_session = fixtures::subagent_session(session.id, "codex", Some("gpt-5"));
    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &session,
            "Working session",
            Some("codex"),
            Some(ActivityStatus::Active),
        ),
        subagents: vec![fixtures::tree_entry(
            child_session.id,
            session.id,
            0,
            "scout",
            "Investigating",
            ActivityStatus::Active,
            Some("gpt-5"),
        )],
    };
    let ref_for_tree = reference.clone();
    rt.update(move |w, _| fixtures::subagent_tree(w, ref_for_tree, tree));
    rt.frame(0.0);

    let working_menu = latest_menu(&recorded);
    assert!(
        !find_item(&working_menu, SemanticCommandId::SessionDelete).enabled,
        "Working Session dims Delete session…"
    );
    assert!(find_item(&working_menu, SemanticCommandId::QueuedPromptsOpen).enabled);
    assert!(find_item(&working_menu, SemanticCommandId::ApprovalOpen).enabled);
    assert!(find_item(&working_menu, SemanticCommandId::SubagentBrowse).enabled);
    assert!(!find_item(&working_menu, SemanticCommandId::ComposerPasteExpand).enabled);

    // Adding a Collapsed Paste to the composer draft enables Expand paste.
    rt.update(|w, _| {
        let key = w.model.draft_in_view();
        let long_paste = (0..12)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let _ = w
            .model
            .drafts_mut()
            .draft_mut(key)
            .insert_paste(0..0, &long_paste);
    });
    rt.frame(0.0);
    assert!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::ComposerPasteExpand
        )
        .enabled
    );

    // Opening a Subagent Session dims Subagent-disallowed commands.
    let child_snapshot = fixtures::snapshot(&child_session, "Child subagent");
    let _child_ref = open_session(&mut rt, child_snapshot);
    let subagent_menu = latest_menu(&recorded);
    assert!(!find_item(&subagent_menu, SemanticCommandId::SessionDelete).enabled);
    assert!(!find_item(&subagent_menu, SemanticCommandId::SessionCompact).enabled);
    assert!(!find_item(&subagent_menu, SemanticCommandId::ModelList).enabled);
    assert!(!find_item(&subagent_menu, SemanticCommandId::ModelOptionReasoningCycle).enabled);
    assert!(!find_item(&subagent_menu, SemanticCommandId::ApprovalPostureCycle).enabled);
    assert!(!find_item(&subagent_menu, SemanticCommandId::ComposerPasteExpand).enabled);
    assert!(find_item(&subagent_menu, SemanticCommandId::CommandPaletteOpen).enabled);

    // Moving the Landing to an Unreachable Remote enables Retry remote and dims Origin-reach commands.
    let remote = fixtures::remote("studio", "fp-studio", RemoteStatus::Unavailable);
    let remote_origin = Origin::Remote(remote.name.clone());
    rt.update(move |w, _| {
        fixtures::remotes(w, vec![remote]);
        fixtures::landing_moved(w, remote_origin.clone());
        fixtures::mark_unreachable(w, remote_origin);
    });
    rt.frame(0.0);
    let unreachable_menu = latest_menu(&recorded);
    assert!(find_item(&unreachable_menu, SemanticCommandId::RemoteRetry).enabled);
    assert!(find_item(&unreachable_menu, SemanticCommandId::SettingsOpen).enabled);
    assert!(find_item(&unreachable_menu, SemanticCommandId::ServerRestart).enabled);
    assert!(find_item(&unreachable_menu, SemanticCommandId::CommandPaletteOpen).enabled);
    assert!(!find_item(&unreachable_menu, SemanticCommandId::SessionNew).enabled);
    assert!(!find_item(&unreachable_menu, SemanticCommandId::WorkspaceList).enabled);
}

#[test]
fn title_and_availability_changes_resend_and_unchanged_frames_do_not() {
    let (mut rt, recorded) = attached_mac_window();
    let baseline_count = recorded.menus.borrow().len();
    assert!(
        baseline_count >= 2,
        "opening and attaching each sent a menu set"
    );

    // Repeated frames with no state change send nothing new.
    rt.frame(0.0);
    rt.frame(0.1);
    assert_eq!(recorded.menus.borrow().len(), baseline_count);

    // Typing plain text in the composer changes no title or availability, so sends nothing.
    rt.update(|w, _| {
        w.composer.text.push_str("hello");
        w.composer.set_caret(5);
    });
    rt.frame(0.0);
    assert_eq!(recorded.menus.borrow().len(), baseline_count);

    // Toggling Sidebar changes "Hide sidebar" -> "Show sidebar" and resends once.
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::SidebarToggle).title,
        "Hide sidebar"
    );
    rt.update(|w, tx| w.toggle_sidebar(tx));
    rt.frame(0.0);
    assert_eq!(recorded.menus.borrow().len(), baseline_count + 1);
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::SidebarToggle).title,
        "Show sidebar"
    );

    // Toggling Aside changes "Hide aside" -> "Show aside" and resends once.
    let count_before_aside = recorded.menus.borrow().len();
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::AsideToggle).title,
        "Hide aside"
    );
    rt.update(|w, tx| w.toggle_aside(tx));
    rt.frame(0.0);
    assert_eq!(recorded.menus.borrow().len(), count_before_aside + 1);
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::AsideToggle).title,
        "Show aside"
    );

    // Reopening Aside then narrowing the window so layout closes it resends with "Show aside".
    rt.update(|w, tx| w.toggle_aside(tx));
    rt.frame(0.0);
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::AsideToggle).title,
        "Hide aside"
    );
    let count_before_resize = recorded.menus.borrow().len();
    rt.set_viewport((760.0, OPENING_SIZE.height), 2.0);
    rt.frame(0.0);
    settled(&mut rt);
    assert!(recorded.menus.borrow().len() > count_before_resize);
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::AsideToggle).title,
        "Show aside"
    );
    rt.set_viewport((OPENING_SIZE.width, OPENING_SIZE.height), 2.0);
    rt.frame(0.0);
    settled(&mut rt);

    // Opening a Session changes availability (Session items enable, Choose worktree… dims) and resends.
    let count_before_open = recorded.menus.borrow().len();
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Toggle titles");
    fixtures::worked(&mut snapshot);
    let reference = open_session(&mut rt, snapshot);
    assert!(recorded.menus.borrow().len() > count_before_open);
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::SessionSettle).title,
        "Settle session"
    );
    assert_eq!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::TranscriptFoldsToggle
        )
        .title,
        "Expand all folds"
    );
    assert_eq!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::TranscriptGroupsToggle
        )
        .title,
        "Expand all groups"
    );

    // Settling the Session updates the title to "Unsettle session" and resends.
    let count_before_settle = recorded.menus.borrow().len();
    rt.update(move |w, _| {
        fixtures::listing(
            w,
            vec![fixtures::set_aside(
                fixtures::listed(&session, "Toggle titles"),
                1,
                shaman_protocol::SessionTimestamp(crate::testing::NOW),
            )],
        );
        let _ = reference;
    });
    rt.frame(0.0);
    assert_eq!(recorded.menus.borrow().len(), count_before_settle + 1);
    assert_eq!(
        find_item(&latest_menu(&recorded), SemanticCommandId::SessionSettle).title,
        "Unsettle session"
    );

    // Toggling folds updates "Expand all folds" -> "Collapse all folds" and resends.
    let count_before_folds = recorded.menus.borrow().len();
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::TranscriptFoldsToggle, tx);
    });
    rt.frame(0.0);
    assert_eq!(recorded.menus.borrow().len(), count_before_folds + 1);
    assert_eq!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::TranscriptFoldsToggle
        )
        .title,
        "Collapse all folds"
    );

    // Toggling groups updates "Expand all groups" -> "Collapse all groups" and resends.
    let count_before_groups = recorded.menus.borrow().len();
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::TranscriptGroupsToggle, tx);
    });
    rt.frame(0.0);
    assert_eq!(recorded.menus.borrow().len(), count_before_groups + 1);
    assert_eq!(
        find_item(
            &latest_menu(&recorded),
            SemanticCommandId::TranscriptGroupsToggle
        )
        .title,
        "Collapse all groups"
    );
}

#[test]
fn menus_are_declared_on_macos_alone() {
    for platform in [Platform::Windows, Platform::Linux] {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new()
            .opened_as(layout::opening(None, platform))
            .open();
        let _replies = running(&mut rt);
        rt.frame(0.0);
        rt.update(|w, tx| {
            w.toggle_sidebar(tx);
            w.open_workspace_picker();
        });
        rt.frame(0.0);
        assert!(
            recorded.menus.borrow().is_empty(),
            "{} must never declare a native menu bar",
            platform.name()
        );
    }
}

#[test]
fn menu_command_dispatch_runs_when_clear_and_ignores_stale_clicks_when_covered() {
    let (mut rt, _recorded) = attached_mac_window();

    // Choosing "Command palette" from the menu bar opens the Command Palette.
    rt.update(|w, tx| w.run_menu_command(SemanticCommandId::CommandPaletteOpen, tx));
    rt.frame(0.0);
    assert!(rt.state.model.command_palette().is_open());

    // While the Command Palette stands over the window, a stale menu click does nothing.
    rt.update(|w, tx| w.run_menu_command(SemanticCommandId::WorkspaceList, tx));
    rt.frame(0.0);
    assert!(
        !rt.state.has_picker_open(),
        "stale menu click must not open a picker while an overlay stands over the window"
    );

    // Dismissing the palette lets menu clicks act again.
    rt.update(|w, tx| w.dismiss_palette(tx));
    rt.frame(0.0);
    rt.update(|w, tx| w.run_menu_command(SemanticCommandId::WorkspaceList, tx));
    rt.frame(0.0);
    assert!(rt.state.has_picker_open());
}

#[test]
fn failed_initial_delivery_retries_on_the_next_poll() {
    struct FlakyMenuBar {
        ready: Rc<Cell<bool>>,
        delivered: Rc<RefCell<Vec<Vec<MenuEntry>>>>,
    }

    impl MenuBar for FlakyMenuBar {
        fn set(&mut self, entries: &[MenuEntry]) -> bool {
            if !self.ready.get() {
                return false;
            }
            self.delivered.borrow_mut().push(entries.to_vec());
            true
        }
    }

    let ready = Rc::new(Cell::new(false));
    let delivered = Rc::new(RefCell::new(Vec::new()));
    let (mut rt, _recorded) = attached_mac_window();
    let ready_clone = ready.clone();
    let delivered_clone = delivered.clone();
    rt.update(move |w, _| {
        w.menu_bar = None;
        w.services.menu_bar = Box::new(FlakyMenuBar {
            ready: ready_clone,
            delivered: delivered_clone,
        });
    });

    // While not ready (e.g. Rune MenuError::NotRunning), nothing is cached and nothing is delivered.
    rt.frame(0.0);
    assert!(delivered.borrow().is_empty());
    assert!(rt.state.menu_bar.is_none());

    // Once ready, the next poll delivers the full menu set and caches it.
    ready.set(true);
    rt.frame(0.0);
    assert_eq!(delivered.borrow().len(), 1);
    assert!(rt.state.menu_bar.is_some());

    // Subsequent unchanged polls do not resend.
    rt.frame(0.0);
    assert_eq!(delivered.borrow().len(), 1);
}
