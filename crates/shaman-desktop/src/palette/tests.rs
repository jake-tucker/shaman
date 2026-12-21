use std::cell::Cell;
use std::rc::Rc;

use rune::{Key as RuneKey, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::{CommandGroup, SemanticCommandId, tui_slash_commands};
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::keys::KeySurface;
use shaman_client_model::palette::PaletteRow;
use shaman_protocol::{
    ActivityStatus, Outlook, Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus,
    SessionId, SessionReference, SessionSnapshot, SubagentTreeRevision, SubagentTreeSnapshot,
};

use super::*;
use crate::chords::command_label;
use crate::fixtures;
use crate::os::Recorded;
use crate::platform::Platform;
use crate::subagent::{SUBAGENT_BAR_KEY, SUBAGENT_PICKER_KEY};
use crate::testing::{
    Opened, Opening, element, find, hand, pose, press, rect, running, said_by, text_of,
};
use crate::window::{BAND, Window};

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn primary(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => Mods { ctrl: true, ..BARE },
    }
}

fn primary_shift(platform: Platform) -> Mods {
    Mods {
        shift: true,
        ..primary(platform)
    }
}

fn send_key(rt: &mut Runtime<Window>, key: RuneKey, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn send_chord(rt: &mut Runtime<Window>, platform: Platform, ch: char, shift: bool) {
    let mods = if shift {
        primary_shift(platform)
    } else {
        primary(platform)
    };
    send_key(rt, RuneKey::Command(ch), mods);
}

fn type_query(rt: &mut Runtime<Window>, query: &str) {
    for ch in query.chars() {
        send_key(rt, RuneKey::Text(ch.to_string()), BARE);
    }
}

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

fn attached_window(platform: Platform) -> (Runtime<Window>, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().open();
    let _replies = running(&mut rt);
    rt.update(move |w, _| {
        w.platform = platform;
        w.sidebar.clock = crate::sessions::Clock::Held(Rc::new(Cell::new(crate::testing::NOW)));
    });
    rt.frame(0.0);
    settled(&mut rt);
    (rt, recorded)
}

fn open_session(rt: &mut Runtime<Window>, snapshot: SessionSnapshot) -> SessionReference {
    let reference = SessionReference::new(Outlook::Local, snapshot.session.id);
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

fn focused_key(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn focused_path(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .map(|e| e.path)
}

fn a11y_has_state(node: &serde_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|v| v.as_array())
        .is_some_and(|states| states.iter().any(|s| s.as_str() == Some(state)))
}

fn find_a11y_node<'a>(tree: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if tree.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(tree);
    }
    if let Some(children) = tree.get("children").and_then(|c| c.as_array()) {
        for child in children {
            if let Some(found) = find_a11y_node(child, key) {
                return Some(found);
            }
        }
    }
    None
}

/// Moves the keyboard to the button keyed `key` by Tab, and presses it by Space.
fn press_by_keys(rt: &mut Runtime<Window>, key: &str) {
    let bare = Mods::default();
    for _ in 0..200 {
        let held = rt
            .elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key);
        if held.as_deref() == Some(key) {
            rt.key(KeyEvent {
                key: Key::Text(" ".into()),
                mods: bare,
            });
            rt.frame(0.0);
            return;
        }
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: bare,
        });
        rt.frame(0.0);
    }
    panic!("Tab never reaches {key:?}");
}

#[test]
fn band_button_stands_before_aside_toggle_on_all_platforms_and_is_absent_in_whole_window_states() {
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, platform.name());
        settled(&mut rt);

        let aside_toggle = rect(&rt, "aside-toggle");
        let header = rect(&rt, "band-header");
        let button_el = element(&rt, PALETTE_BUTTON_KEY);
        let button = rect(&rt, PALETTE_BUTTON_KEY);

        assert_eq!(button_el.role, "button");
        assert_eq!(button_el.label.as_deref(), Some(PALETTE_BUTTON_LABEL));
        assert!(
            button.x >= header.right(),
            "{}: palette button stands after band header ({button:?} vs {header:?})",
            platform.name()
        );
        assert!(
            button.right() <= aside_toggle.x,
            "{}: palette button stands left of aside toggle ({button:?} vs {aside_toggle:?})",
            platform.name()
        );
        assert!(
            button.y >= 0.0 && button.bottom() <= BAND,
            "{}: palette button sits inside the band ({button:?})",
            platform.name()
        );

        let expected_chord = command_label(platform, SemanticCommandId::CommandPaletteOpen)
            .expect("palette has a chord on every platform");
        let a11y = rt.accessibility_json();
        let node = find_a11y_node(&a11y, PALETTE_BUTTON_KEY).expect("palette button in a11y tree");
        assert_eq!(
            node.get("name").and_then(|v| v.as_str()),
            Some(PALETTE_BUTTON_LABEL)
        );
        // Closing the Aside keeps the button immediately left of the Aside toggle.
        rt.update(|w, _| w.panes.aside.set_open(false));
        settled(&mut rt);
        let button_closed = rect(&rt, PALETTE_BUTTON_KEY);
        let aside_toggle_closed = rect(&rt, "aside-toggle");
        assert!(
            button_closed.right() <= aside_toggle_closed.x,
            "{}: palette button stays left of aside toggle when aside is closed ({button_closed:?} vs {aside_toggle_closed:?})",
            platform.name()
        );
        assert_eq!(
            expected_chord,
            match platform {
                Platform::Mac => "⇧⌘P",
                Platform::Windows | Platform::Linux => "Ctrl+Shift+P",
            }
        );

        // Pressing the band button opens the Command Palette. Rune draws Windows' caption buttons on Windows whichever
        // platform's window is laid out, over the end of a band that keeps clear of none, where the keys press it.
        let covered = find(&rt, "rune-caption-minimize")
            .is_some_and(|_| rect(&rt, "rune-caption-minimize").x < button_closed.right());
        assert!(
            !covered || platform != Platform::Windows,
            "the band keeps clear of the caption buttons: {button_closed:?}"
        );
        if covered {
            press_by_keys(&mut rt, PALETTE_BUTTON_KEY);
        } else {
            press(&mut rt, PALETTE_BUTTON_KEY);
        }
        assert!(
            rt.state.model.command_palette().is_open(),
            "{}: pressing palette button opens palette",
            platform.name()
        );
        assert!(find(&rt, PALETTE_PANEL_KEY).is_some());
    }

    // Absent in every whole-window state.
    for scene in [
        "opening",
        "starting",
        "start-failed",
        "stopped",
        "does-not-last-mac",
    ] {
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, scene);
        assert!(
            find(&rt, PALETTE_BUTTON_KEY).is_none(),
            "{scene}: palette button must be absent in whole-window state"
        );
    }
}

#[test]
fn palette_stands_at_top_centre_under_band_560_wide_capped_at_twelve_rows_with_no_scrim() {
    for platform in Platform::ALL {
        let (mut rt, _) = attached_window(platform);
        send_chord(&mut rt, platform, 'p', true);

        assert!(rt.state.model.command_palette().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::CommandPalette);

        let win = rect(&rt, "window");
        let panel = rect(&rt, PALETTE_PANEL_KEY);
        let list = rect(&rt, PALETTE_LIST_KEY);
        let search = element(&rt, PALETTE_SEARCH_KEY);

        assert!(
            (panel.w - PALETTE_WIDTH).abs() <= 1.0,
            "{}: panel should be ~560pt wide, got {}",
            platform.name(),
            panel.w
        );
        assert!(
            ((panel.x + panel.w / 2.0) - win.w / 2.0).abs() <= 1.0,
            "{}: panel should be horizontally centred ({panel:?} in {win:?})",
            platform.name()
        );
        assert!(
            panel.y >= BAND && panel.y <= BAND + 16.0,
            "{}: panel should stand just under the band ({panel:?})",
            platform.name()
        );
        assert_eq!(search.label.as_deref(), Some(PALETTE_PLACEHOLDER));
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(PALETTE_SEARCH_KEY),
            "{}: search field holds focus on open",
            platform.name()
        );
        // Up to 12 rows high (each row is 28pt in the neutral kit -> <= 336pt).
        assert!(
            list.h <= 12.0 * 28.0 + 1.0 && list.h >= 12.0 * 28.0 - 1.0,
            "{}: list height should cap at 12 rows (336pt), got {}",
            platform.name(),
            list.h
        );
        // No scrim anywhere in the view.
        assert!(
            rt.elements()
                .iter()
                .all(|e| !e.key.as_deref().is_some_and(|k| k.contains("scrim"))),
            "{}: palette must draw no scrim",
            platform.name()
        );
    }
}

#[test]
fn empty_query_shows_headers_passed_over_by_list_keys_and_row_layout_with_chords_and_reasons() {
    for platform in Platform::ALL {
        let (mut rt, _) = attached_window(platform);
        send_chord(&mut rt, platform, 'p', true);

        // Session header stands first, disabled, and active selection starts on SessionNew.
        let header = element(&rt, palette_header_key(CommandGroup::Session));
        assert_eq!(
            text_of(&rt, palette_header_key(CommandGroup::Session)),
            "Session"
        );
        assert_eq!(header.role, "presentation");

        let rows = rt.state.command_palette_rows();
        assert_eq!(
            rt.state.model.active_palette_command(&rows),
            Some(SemanticCommandId::SessionNew)
        );

        // Enabled row: title on the left, platform-formatted chord on the right.
        let title_r = rect(&rt, &palette_row_title_key(SemanticCommandId::SessionNew));
        let key_r = rect(
            &rt,
            &palette_row_key_hint_key(SemanticCommandId::SessionNew),
        );
        assert!(title_r.right() < key_r.x);
        assert_eq!(
            text_of(
                &rt,
                &palette_row_key_hint_key(SemanticCommandId::SessionNew)
            ),
            match platform {
                Platform::Mac => "⌘N",
                Platform::Windows | Platform::Linux => "Ctrl+N",
            }
        );

        // Dimmed row with a chord (ApprovalOpen): title, then reason, then chord on the right.
        // Step down so ApprovalOpen is mounted in the virtualized list.
        let approval_row_key = palette_row_key(SemanticCommandId::ApprovalOpen);
        assert!(find(&rt, &approval_row_key).is_some());
        let app_title = rect(&rt, &palette_row_title_key(SemanticCommandId::ApprovalOpen));
        let app_reason = rect(
            &rt,
            &palette_row_reason_key(SemanticCommandId::ApprovalOpen),
        );
        let app_key = rect(
            &rt,
            &palette_row_key_hint_key(SemanticCommandId::ApprovalOpen),
        );
        assert!(app_title.right() <= app_reason.x);
        assert!(app_reason.right() <= app_key.x);
        assert_eq!(
            text_of(
                &rt,
                &palette_row_reason_key(SemanticCommandId::ApprovalOpen)
            ),
            "No intervention is pending"
        );
        assert_eq!(
            text_of(
                &rt,
                &palette_row_key_hint_key(SemanticCommandId::ApprovalOpen)
            ),
            match platform {
                Platform::Mac => "⌘I",
                Platform::Windows | Platform::Linux => "Ctrl+I",
            }
        );

        // One step per session command crosses the Workspace header onto WorkspaceList.
        for _ in rows
            .iter()
            .skip(1)
            .take_while(|row| matches!(row, PaletteRow::Command(_)))
        {
            send_key(&mut rt, RuneKey::Down, BARE);
        }
        assert_eq!(
            rt.state.model.active_palette_command(&rows),
            Some(SemanticCommandId::WorkspaceList),
            "{}: list keys pass straight over the Workspace header",
            platform.name()
        );
        // Stepping up crosses back over the Workspace header onto SubagentBrowse.
        send_key(&mut rt, RuneKey::Up, BARE);
        assert_eq!(
            rt.state.model.active_palette_command(&rows),
            Some(SemanticCommandId::SubagentBrowse)
        );

        // On macOS alone, ⌃N and ⌃P also step the list.
        if platform == Platform::Mac {
            send_key(&mut rt, RuneKey::Command('n'), Mods { ctrl: true, ..BARE });
            assert_eq!(
                rt.state.model.active_palette_command(&rows),
                Some(SemanticCommandId::WorkspaceList)
            );
            send_key(&mut rt, RuneKey::Command('p'), Mods { ctrl: true, ..BARE });
            assert_eq!(
                rt.state.model.active_palette_command(&rows),
                Some(SemanticCommandId::SubagentBrowse)
            );
        }

        // Neither CommandPaletteOpen nor any of the TUI's own commands appear when query is empty.
        assert!(!rows.iter().any(|r| matches!(
            r,
            PaletteRow::Command(c) if c.id == SemanticCommandId::CommandPaletteOpen || c.tui_only
        )));
    }
}

#[test]
fn query_matches_aliases_omits_headers_and_shows_the_tuis_commands_last_and_dimmed() {
    let (mut rt, _) = attached_window(Platform::Mac);
    let session = fixtures::session();
    let snap = fixtures::snapshot(&session, "Feature work");
    open_session(&mut rt, snap);

    send_chord(&mut rt, Platform::Mac, 'p', true);

    // "mv" finds Move session first, with no headers.
    type_query(&mut rt, "mv");
    let rows = rt.state.command_palette_rows();
    assert!(rows.iter().all(|r| matches!(r, PaletteRow::Command(_))));
    assert!(find(&rt, palette_header_key(CommandGroup::Session)).is_none());
    assert_eq!(
        rt.state.model.active_palette_command(&rows),
        Some(SemanticCommandId::SessionMove)
    );
    assert_eq!(
        text_of(&rt, &palette_row_title_key(SemanticCommandId::SessionMove)),
        "Move session"
    );

    // Close and re-open to test each of the TUI's own commands on a match.
    send_key(&mut rt, RuneKey::Escape, BARE);
    let tui_queries = [
        ("serve", SemanticCommandId::ServeOpen),
        ("themes", SemanticCommandId::ThemeList),
    ];
    assert_eq!(tui_queries.len(), tui_slash_commands().count());

    for (query, expected_id) in tui_queries {
        send_chord(&mut rt, Platform::Mac, 'p', true);
        type_query(&mut rt, query);
        let rows = rt.state.command_palette_rows();
        let tui_pos = rows
            .iter()
            .position(|r| matches!(r, PaletteRow::Command(c) if c.id == expected_id))
            .unwrap_or_else(|| panic!("{query} should match {expected_id:?}"));
        assert!(
            rows[tui_pos..]
                .iter()
                .all(|r| matches!(r, PaletteRow::Command(c) if c.tui_only)),
            "{query}: TUI commands must appear last"
        );
        assert_eq!(
            text_of(&rt, &palette_row_key_hint_key(expected_id)),
            IN_THE_TERMINAL,
            "{query}: TUI command reads 'in the terminal' where a key would be"
        );
        // Read by a screen reader as dimmed with its reason as its description.
        let a11y = rt.accessibility_json();
        let row_key = palette_row_key(expected_id);
        let node = find_a11y_node(&a11y, &row_key)
            .unwrap_or_else(|| panic!("{row_key} in accessibility tree"));
        assert!(
            a11y_has_state(node, "disabled"),
            "{query}: TUI row must be aria-disabled: {node:?}"
        );
        assert!(
            node.get("description")
                .and_then(|v| v.as_str())
                .is_some_and(|d| d.contains("isn't in the desktop app yet")),
            "{query}: TUI row description: {node:?}"
        );

        // Select it and press Return: does nothing, palette stays open.
        rt.update(move |w, _| w.model.command_palette_mut().select(expected_id));
        rt.frame(0.0);
        send_key(&mut rt, RuneKey::Enter, BARE);
        assert!(
            rt.state.model.command_palette().is_open(),
            "{query}: Return on a TUI command does nothing"
        );
        send_key(&mut rt, RuneKey::Escape, BARE);
    }

    // Query with no matches shows the empty message.
    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "zzzzzz");
    assert!(find(&rt, PALETTE_EMPTY_KEY).is_some());
    assert_eq!(text_of(&rt, PALETTE_EMPTY_KEY), "No commands found");
}

#[test]
fn dimmed_row_is_reached_by_list_keys_read_by_screen_reader_and_does_nothing_on_return() {
    let (mut rt, _) = attached_window(Platform::Windows);
    send_chord(&mut rt, Platform::Windows, 'p', true);

    // Step down 3 times from SessionNew -> SessionSidekick -> SessionList -> SessionSettle (dimmed on Landing).
    for _ in 0..3 {
        send_key(&mut rt, RuneKey::Down, BARE);
    }
    let rows = rt.state.command_palette_rows();
    assert_eq!(
        rt.state.model.active_palette_command(&rows),
        Some(SemanticCommandId::SessionSettle)
    );

    let row_key = palette_row_key(SemanticCommandId::SessionSettle);
    let a11y = rt.accessibility_json();
    let node = find_a11y_node(&a11y, &row_key).expect("dimmed row in accessibility tree");
    assert_eq!(
        node.get("name").and_then(|v| v.as_str()),
        Some("Settle session")
    );
    assert!(
        a11y_has_state(node, "disabled"),
        "dimmed row must be announced as disabled/dimmed: {node:?}"
    );
    assert!(
        a11y_has_state(node, "selected"),
        "dimmed row reached by list keys must be selected: {node:?}"
    );
    assert_eq!(
        node.get("description").and_then(|v| v.as_str()),
        Some("Open a session to settle it"),
        "dimmed row must carry its reason as description: {node:?}"
    );
    assert_eq!(
        text_of(
            &rt,
            &palette_row_reason_key(SemanticCommandId::SessionSettle)
        ),
        "Open a session to settle it"
    );

    // Return does nothing and keeps the palette open.
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(rt.state.model.command_palette().is_open());

    // Pressing the dimmed row with the pointer also does nothing.
    press(&mut rt, &row_key);
    assert!(rt.state.model.command_palette().is_open());
}

#[test]
fn choosing_command_shuts_palette_and_runs_it_or_opens_picker_in_its_place() {
    let (mut rt, _) = attached_window(Platform::Mac);
    assert!(rt.state.panes.aside.is_open());

    // 1. In-place command: "Hide aside" shuts palette, closes Aside, and restores focus to composer.
    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "aside");
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(!rt.state.panes.aside.is_open());
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    assert!(rt.state.composer.focused);

    // 2. Command that opens a picker: "Switch workspace" shuts palette and opens Workspace Picker in its place.
    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "switch workspace");
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(rt.state.model.workspace_picker().is_open());
    assert_eq!(rt.state.model.key_surface(), KeySurface::WorkspacePicker);
    assert!(rt.state.pickers.workspace_search.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("workspace-picker-search"));

    // Dismiss Workspace Picker, then test clicking "Restart server" opens Restart dialog in the palette's place.
    send_key(&mut rt, RuneKey::Escape, BARE);
    assert!(!rt.state.model.workspace_picker().is_open());

    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "restart server");
    press(&mut rt, &palette_row_key(SemanticCommandId::ServerRestart));
    assert!(!rt.state.model.command_palette().is_open());
    assert!(rt.state.restart_dialog_open());

    // Cancel Restart dialog, then test "Choose sidebar scope" opens scope menu.
    send_key(&mut rt, RuneKey::Escape, BARE);
    assert!(!rt.state.restart_dialog_open());
    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "sidebar scope");
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(rt.state.sidebar.choosing_scope);
    send_key(&mut rt, RuneKey::Escape, BARE);

    // 3. "Browse subagents" opens the docked Subagent Picker when a Subagent is working.
    let parent = fixtures::session();
    let mut snap = fixtures::snapshot(&parent, "Parent");
    fixtures::still_working(&mut snap);
    let parent_ref = open_session(&mut rt, snap);
    let child_id = SessionId::new();
    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &parent,
            "Parent",
            Some("claude"),
            Some(ActivityStatus::Active),
        ),
        subagents: vec![fixtures::tree_entry(
            child_id,
            parent.id,
            0,
            "scout",
            "Explore",
            ActivityStatus::Active,
            Some("claude-sonnet-4-6"),
        )],
    };
    rt.update(move |w, _| fixtures::subagent_tree(w, parent_ref, tree));
    rt.frame(0.0);

    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "subagents");
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(rt.state.model.subagent_picker().is_open());
    assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentPicker);
    assert_eq!(focused_key(&rt).as_deref(), Some(SUBAGENT_PICKER_KEY));
}

#[test]
fn esc_outside_press_and_chord_shut_palette_and_restore_keys_to_where_they_were() {
    for platform in Platform::ALL {
        let (mut rt, recorded) = attached_window(platform);

        // 1. From Composer -> Esc returns to Composer.
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        send_chord(&mut rt, platform, 'p', true);
        assert!(rt.state.model.command_palette().is_open());
        // Other window chords (like ⌘B / Ctrl+B) do not fire while palette is open.
        let sidebar_before = rt.state.panes.sidebar.is_open();
        send_chord(&mut rt, platform, 'b', false);
        assert_eq!(rt.state.panes.sidebar.is_open(), sidebar_before);
        assert!(rt.state.model.command_palette().is_open());

        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(!rt.state.model.command_palette().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        assert!(rt.state.composer.focused);

        // 2. From Sidebar search box -> outside press returns to Sidebar search box.
        send_chord(&mut rt, platform, 'l', false);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
        assert!(rt.state.sidebar.search.focused);
        send_chord(&mut rt, platform, 'p', true);
        assert!(rt.state.model.command_palette().is_open());
        // Click outside the palette panel (bottom-left of window).
        rt.pointer_down(20.0, 600.0);
        rt.pointer_up(20.0, 600.0);
        rt.frame(0.0);
        assert!(!rt.state.model.command_palette().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
        assert!(
            rt.state.sidebar.search.focused
                && focused_path(&rt).is_some_and(|p| p.contains("sidebar-search")),
            "{}: outside press must restore Sidebar search focus",
            platform.name()
        );

        // 3. From Aside -> toggle chord ⇧⌘P / Ctrl+Shift+P returns to Aside.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        send_chord(&mut rt, platform, 'p', true);
        assert!(rt.state.model.command_palette().is_open());
        send_chord(&mut rt, platform, 'p', true);
        assert!(!rt.state.model.command_palette().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        assert!(rt.state.aside_focused);
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));

        // 4. From QueuedPrompts -> Esc returns to QueuedPrompts.
        let s = fixtures::session();
        let mut snap = fixtures::snapshot(&s, "Queued work");
        fixtures::still_working(&mut snap);
        snap.prompts.push(Prompt {
            id: PromptId::new(),
            text: "Queued follow-up".to_owned(),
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
        open_session(&mut rt, snap);
        rt.update(|w, _| w.open_queued_prompts());
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);
        send_chord(&mut rt, platform, 'p', true);
        assert!(rt.state.model.command_palette().is_open());
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(!rt.state.model.command_palette().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);

        // 5. On macOS, ⌘Q still quits even while palette is open.
        if platform == Platform::Mac {
            let quits_before = *recorded.quits.borrow();
            send_chord(&mut rt, platform, 'p', true);
            assert!(rt.state.model.command_palette().is_open());
            send_chord(&mut rt, platform, 'q', false);
            assert_eq!(
                *recorded.quits.borrow(),
                quits_before + 1,
                "macOS ⌘Q must still quit while palette is open"
            );
        }
    }
}

#[test]
fn palette_opens_in_subagent_session_and_is_blocked_when_anything_stands_over_window() {
    // Opens in a Subagent's Session and returns focus to the Subagent bar on Esc.
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "subagent-session");
    settled(&mut rt);
    let platform = rt.state.platform;
    assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentBar);

    send_chord(&mut rt, platform, 'p', true);
    assert!(
        rt.state.model.command_palette().is_open(),
        "palette must open in a Subagent's Session"
    );
    type_query(&mut rt, "model");
    assert_eq!(
        text_of(&rt, &palette_row_reason_key(SemanticCommandId::ModelList)),
        "A subagent's model and posture cannot be changed"
    );
    send_key(&mut rt, RuneKey::Escape, BARE);
    assert!(!rt.state.model.command_palette().is_open());
    assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentBar);
    assert_eq!(focused_key(&rt).as_deref(), Some(SUBAGENT_BAR_KEY));

    // Blocked under every overlay and whole-window state.
    for scene in [
        "starting",
        "reconnecting",
        "restart-confirm",
        "diff-sheet",
        "workspace-picker",
        "worktree-picker",
        "directory-browser",
        "sidebar-menu",
    ] {
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, scene);
        let p = rt.state.platform;
        send_chord(&mut rt, p, 'p', true);
        assert!(
            !rt.state.model.command_palette().is_open(),
            "{scene}: palette must not open while something stands over the window"
        );
    }
}

#[test]
fn chord_for_unavailable_listed_command_is_refused_with_exact_palette_sentence_on_composer_line() {
    for platform in Platform::ALL {
        let (mut rt, _) = attached_window(platform);

        // Compare each chord refusal against the exact reason the Command Palette shows.
        for (ch, shift, id) in [
            ('i', false, SemanticCommandId::ApprovalOpen),
            ('r', false, SemanticCommandId::RemoteRetry),
            ('e', false, SemanticCommandId::ComposerPasteExpand),
            ('t', false, SemanticCommandId::ModelOptionReasoningCycle),
        ] {
            let expected = rt
                .state
                .model
                .command_availability(id, &rt.state.availability_context())
                .reason()
                .unwrap_or_else(|| panic!("{id:?} should be unavailable"))
                .to_owned();
            send_chord(&mut rt, platform, ch, shift);
            assert_eq!(
                said_by(&rt, "composer-status").as_deref(),
                Some(expected.as_str()),
                "{} {:?}: chord refusal must match availability sentence",
                platform.name(),
                id
            );
        }

        // In a Subagent's Session, ⇧⌘M (ModelList), ⌘G (ApprovalPostureCycle), and ⌘E (ComposerPasteExpand) refuse
        // with their exact availability sentences on the composer line.
        pose(&mut rt, "subagent-session");
        rt.update(move |w, _| w.platform = platform);
        rt.frame(0.0);
        for (ch, shift, id) in [
            ('m', true, SemanticCommandId::ModelList),
            ('g', false, SemanticCommandId::ApprovalPostureCycle),
            ('e', false, SemanticCommandId::ComposerPasteExpand),
        ] {
            let expected = rt
                .state
                .model
                .command_availability(id, &rt.state.availability_context())
                .reason()
                .unwrap_or_else(|| panic!("{id:?} should be unavailable in Subagent Session"))
                .to_owned();
            send_chord(&mut rt, platform, ch, shift);
            assert_eq!(
                said_by(&rt, "composer-status").as_deref(),
                Some(expected.as_str()),
                "{} {:?} in Subagent Session: chord refusal must match availability sentence",
                platform.name(),
                id
            );
        }

        // On an unreachable Remote, ⌘O (WorkspaceList) refuses with the exact unreachable sentence.
        let (mut rt, _) = attached_window(platform);
        let studio = Outlook::Remote("studio".to_owned());
        rt.update(move |w, _| {
            let _ = w.apply(ClientEvent::Reader(ReaderAct::TurnOutlook(studio.clone())));
            let _ = w.apply(ClientEvent::Catalog {
                origin: studio,
                event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                    attempt: 2,
                    retry_in: std::time::Duration::from_millis(5),
                    unreachable: None,
                })),
                moment: std::time::Instant::now(),
            });
        });
        rt.frame(0.0);
        let expected = rt
            .state
            .model
            .command_availability(
                SemanticCommandId::WorkspaceList,
                &rt.state.availability_context(),
            )
            .reason()
            .expect("WorkspaceList unavailable on unreachable Remote")
            .to_owned();
        send_chord(&mut rt, platform, 'o', false);
        assert_eq!(
            said_by(&rt, "composer-status").as_deref(),
            Some(expected.as_str()),
            "{}: unreachable WorkspaceList chord refusal",
            platform.name()
        );
        assert!(!rt.state.model.workspace_picker().is_open());
    }
}

#[test]
fn look_into_returns_to_composer_on_escape_and_current_machine() {
    for cancel in [true, false] {
        let (mut rt, _) = attached_window(Platform::Mac);
        rt.set_viewport((530., 680.), 2.);
        settled(&mut rt);
        send_chord(&mut rt, Platform::Mac, 'p', true);
        type_query(&mut rt, "Look into");
        send_key(&mut rt, RuneKey::Enter, BARE);
        settled(&mut rt);
        assert!(rt.state.sidebar.choosing_scope);
        if cancel {
            send_key(&mut rt, RuneKey::Escape, BARE);
        } else {
            press(
                &mut rt,
                &crate::sessions::head::outlook_key(&Outlook::Local),
            );
        }
        settled(&mut rt);
        assert!(!rt.state.sidebar.choosing_scope);
        assert!(!rt.state.panes.sidebar.is_peeking());
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        assert!(rt.state.composer.focused);
    }
}

#[test]
fn pairing_from_the_palette_focuses_paste_while_searching() {
    let (mut rt, _) = attached_window(Platform::Mac);
    send_chord(&mut rt, Platform::Mac, 'p', true);
    type_query(&mut rt, "pair with a remote");
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(rt.state.model.discovery.is_looking());
    assert!(element(&rt, "invite-retry").focused);
}
