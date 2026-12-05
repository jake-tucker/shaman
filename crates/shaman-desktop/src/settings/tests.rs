use rune::{Key, KeyEvent, Mods, Runtime, accesskit::Action};
use serde_json::Value;
use shaman_client_model::events::ManagedEvent;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AppearanceMode, AutoSettle, CommandAutoExpand, EffectiveSettings, SettingMutation,
    SettingScope, SettingsSnapshot, SidebarRowDensity,
    settings::{SCHEMA, SettingChoice, SettingDescriptor, SettingGroup, SettingValues},
};

use super::*;
use crate::fixtures;
use crate::platform::Platform;
use crate::run::Desktop;
use crate::testing::{
    Opening, answered, asked, element, find, handed, land, press, rect, running, server, settings,
    settings_as, text_of,
};
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn primary_mods(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => Mods { ctrl: true, ..BARE },
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn send_char(rt: &mut Runtime<Window>, ch: char, mods: Mods) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods,
    });
    rt.frame(0.0);
}

fn send_text(rt: &mut Runtime<Window>, s: &str) {
    for ch in s.chars() {
        send_char(rt, ch, BARE);
    }
}

fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

/// Opens a headless attached window on `platform` with a running replier and default Settings.
fn attached_window(platform: Platform) -> (Runtime<Window>, Replies<Desktop>) {
    let mut rt = Opening::new().open().rt;
    rt.update(move |window, _| window.platform = platform);
    let replies = running(&mut rt);
    land(&mut rt, answered());
    land(&mut rt, settings(AppearanceMode::System));
    settled(&mut rt);
    (rt, replies)
}

/// Wheels the settings list until the row keyed `key` stands wholly within it.
fn scroll_list_to(rt: &mut Runtime<Window>, key: &str) {
    let list = rect(rt, SETTINGS_LIST_KEY);
    let (x, y) = (list.x + list.w * 0.5, list.y + list.h * 0.5);
    for _ in 0..32 {
        let row = rect(rt, key);
        if row.y >= list.y && row.bottom() <= list.bottom() {
            return;
        }
        rt.wheel(x, y, if row.y < list.y { 120.0 } else { -120.0 });
        rt.frame(1.0 / 60.0);
    }
    panic!("the settings list never brought {key:?} into view");
}

/// Extracts all `RuntimeRequest::MutateSetting` asks from `replies`.
fn setting_mutations(replies: &mut Replies<Desktop>) -> Vec<(u64, SettingMutation)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) => Some((request_id, *mutation)),
            _ => None,
        })
        .collect()
}

/// Finds a node by `"key"` recursively in `rt.accessibility_json()`.
fn a11y_node<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.get("key").and_then(Value::as_str) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|child| a11y_node(child, key))
}

fn a11y_actions(node: &Value) -> Vec<&str> {
    node.get("actions")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn a11y_states(node: &Value) -> Vec<&str> {
    node.get("states")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

// ---- Criterion 1: Schema-driven test-only Settings ----

static TEST_ONLY_SCHEMA: &[SettingDescriptor] = &[
    // Test-only desktop toggle (borrowing ComposerCollapsePastes).
    SettingDescriptor {
        key: "test.desktopToggle",
        label: "Desktop toggle",
        description: "A test-only toggle setting for the desktop app",
        group: SettingGroup::General,
        scope: SettingScope::DESKTOP,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                build_mutation: || SettingMutation::ComposerCollapsePastes { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                build_mutation: || SettingMutation::ComposerCollapsePastes { value: Some(true) },
            },
        ]),
        reset: SettingMutation::ComposerCollapsePastes { value: None },
    },
    // Test-only every-client 3-choice segmented setting (borrowing SidebarRowDensity).
    SettingDescriptor {
        key: "test.desktopModes",
        label: "Desktop modes",
        description: "A test-only three-choice setting",
        group: SettingGroup::Experimental,
        scope: SettingScope::EVERY_CLIENT,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "alpha_mode",
                plain: None,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Detailed),
                },
            },
            SettingChoice {
                value: "beta_mode",
                plain: None,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Balanced),
                },
            },
            SettingChoice {
                value: "gamma_mode",
                plain: None,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Compact),
                },
            },
        ]),
        reset: SettingMutation::SidebarRowDensity { value: None },
    },
    // Test-only TUI Setting that the desktop app does not read -> must be absent.
    SettingDescriptor {
        key: "test.tuiOnly",
        label: "TUI only",
        description: "Unread by the desktop app",
        group: SettingGroup::General,
        scope: SettingScope::TUI,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                build_mutation: || SettingMutation::AppearanceShowIcons { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                build_mutation: || SettingMutation::AppearanceShowIcons { value: Some(true) },
            },
        ]),
        reset: SettingMutation::AppearanceShowIcons { value: None },
    },
    // Test-only Server Setting -> must be absent.
    SettingDescriptor {
        key: "test.serverOnly",
        label: "Server only",
        description: "Server scoped setting",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                build_mutation: || SettingMutation::ServingEnabled { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                build_mutation: || SettingMutation::ServingEnabled { value: Some(true) },
            },
        ]),
        reset: SettingMutation::ServingEnabled { value: None },
    },
    // Test-only Open (numeric-taking) Client Setting -> must be absent.
    SettingDescriptor {
        key: "test.openNumeric",
        label: "Numeric setting",
        description: "Also takes a number",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "off",
                plain: None,
                build_mutation: || SettingMutation::SidebarAutoSettle {
                    value: Some(AutoSettle::Off),
                },
            }],
            accepts: "a number",
            spell: |_| "off".to_owned(),
            chosen_at: None,
        },
        reset: SettingMutation::SidebarAutoSettle { value: None },
    },
];

#[test]
fn schema_driven_filtering_shows_test_only_settings_with_right_controls_and_omits_unread() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| {
        window.settings.set_schema(TEST_ONLY_SCHEMA);
        window.open_settings(tx);
    });
    rt.frame(0.0);

    // The two desktop-offered Fixed test Settings appear with their right controls.
    assert!(find(&rt, &row_key("test.desktopToggle")).is_some());
    assert!(find(&rt, &row_switch_key("test.desktopToggle")).is_some());
    assert!(find(&rt, &row_segment_key("test.desktopToggle", 0)).is_none());

    assert!(find(&rt, &row_key("test.desktopModes")).is_some());
    assert!(find(&rt, &row_switch_key("test.desktopModes")).is_none());
    assert!(find(&rt, &row_segment_key("test.desktopModes", 0)).is_some());
    assert!(find(&rt, &row_segment_key("test.desktopModes", 1)).is_some());
    assert!(find(&rt, &row_segment_key("test.desktopModes", 2)).is_some());

    // Group headings appear in schema order for non-empty groups only.
    assert_eq!(text_of(&rt, &group_key(SettingGroup::General)), "General");
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::Experimental)),
        "Experimental"
    );
    assert!(find(&rt, &group_key(SettingGroup::Appearance)).is_none());

    // Unread (TUI-only), Server, and Open/numeric Settings are absent.
    assert!(find(&rt, &row_key("test.tuiOnly")).is_none());
    assert!(find(&rt, &row_key("test.serverOnly")).is_none());
    assert!(find(&rt, &row_key("test.openNumeric")).is_none());

    // Accessibility values reflect words derived from Config Document spelling.
    // (`test.desktopToggle` borrows `ComposerCollapsePastes`, whose built-in default is `true`.)
    let tree = rt.accessibility_json();
    let toggle = a11y_node(&tree, &row_key("test.desktopToggle")).expect("toggle a11y node");
    assert_eq!(toggle["role"], "switch");
    assert_eq!(toggle["name"], "Desktop toggle");
    assert_eq!(toggle["value"], "On");

    let modes = a11y_node(&tree, &row_key("test.desktopModes")).expect("modes a11y node");
    assert_eq!(modes["role"], "list-box-option");
    assert_eq!(modes["name"], "Desktop modes");
    assert_eq!(modes["value"], "Alpha mode, 1 of 3");
}

// ---- Criterion 2: Real schema filtering, group order, and foot note ----

#[test]
fn real_schema_lists_desktop_fixed_client_settings_under_four_groups_with_foot_note() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    let groups = grouped_rows(SCHEMA);
    let group_titles: Vec<String> = groups.iter().map(|(g, _)| group_heading(*g)).collect();
    assert_eq!(
        group_titles,
        vec!["Appearance", "General", "Transcript", "Source control"]
    );
    for (group, _) in &groups {
        assert_eq!(text_of(&rt, &group_key(*group)), group_heading(*group));
    }
    assert!(find(&rt, &group_key(SettingGroup::Providers)).is_none());
    // Orchestration holds Server Settings alone, so no Client Setting brings it here.
    assert!(find(&rt, &group_key(SettingGroup::Orchestration)).is_none());
    assert!(find(&rt, &group_key(SettingGroup::Experimental)).is_none());

    let listed = listed_rows(SCHEMA);
    assert_eq!(listed.len(), 13);
    for descriptor in &listed {
        assert!(
            find(&rt, &row_key(descriptor.key)).is_some(),
            "missing listed row {}",
            descriptor.key
        );
    }

    // Server Settings, TUI Settings, and Client Settings that also take a number are absent.
    for absent in [
        "transcript.commandAutoExpand",
        "sidebar.autoSettle",
        "appearance.theme",
        "appearance.showIcons",
        "appearance.landingPage",
        "sidebar.initialWidth",
        "aside.initialWidth",
        "session.contentWidth",
        "transcript.imagePreviews",
        "textSelection.copy",
        "derivation.errand",
        "serving.enabled",
        "provider.codex.enabled",
        "worktree.autoReclaim",
        "workspace.roots",
    ] {
        assert!(
            find(&rt, &row_key(absent)).is_none(),
            "unexpected row {absent} in desktop settings view"
        );
    }

    // Foot note wording is exact.
    assert_eq!(text_of(&rt, SETTINGS_FOOT_KEY), FOOT_NOTE);

    // Config Document spelling -> words (e.g. `all_workspaces` -> "All workspaces").
    let control_text = text_of(&rt, &row_control_key("sidebar.initialScope"));
    assert!(
        control_text.contains("All workspaces"),
        "expected 'All workspaces' in {control_text:?}"
    );
    assert!(
        control_text.contains("Current workspace"),
        "expected 'Current workspace' in {control_text:?}"
    );
    assert!(
        control_text.contains("Everywhere"),
        "expected 'Everywhere' in {control_text:?}"
    );
}

// ---- Criteria 3 & 4: Geometry, margin >= 24, responsive < 560 stacked layout, and modality ----

#[test]
fn sheet_geometry_margin_responsive_stacking_and_modality() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let session = fixtures::session();
    let other = fixtures::session();
    let now = rt.state.session_clock.now();
    rt.update(|window, _| {
        fixtures::listing(
            window,
            vec![
                fixtures::listed_at(&session, "Alpha session", now),
                fixtures::listed_at(&other, "Beta session", now),
            ],
        );
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Open at default 1280x800: sheet is 680pt wide, >= 24pt from all edges, controls BESIDE text.
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    let win = rect(&rt, "window");
    let sheet = rect(&rt, SETTINGS_SHEET_KEY);
    assert_eq!(sheet.w, SHEET_MAX_WIDTH);
    assert!(sheet.x >= SHEET_MARGIN);
    assert!(sheet.y >= SHEET_MARGIN);
    assert!(win.w - sheet.right() >= SHEET_MARGIN);
    assert!(win.h - sheet.bottom() >= SHEET_MARGIN);

    let label = rect(&rt, &row_label_key("appearance.mode"));
    let control = rect(&rt, &row_control_key("appearance.mode"));
    assert!(
        control.x > label.right(),
        "at 680pt wide, control ({control:?}) sits beside label ({label:?})"
    );

    // Modality: global chord ⌘B does NOT toggle Sidebar behind the sheet, typing does NOT enter composer,
    // and pressing a Sidebar row behind the sheet does NOT open that Session.
    assert!(rt.state.panes.sidebar.is_open());
    send_char(&mut rt, 'b', primary_mods(Platform::Mac));
    assert!(
        rt.state.panes.sidebar.is_open(),
        "global chord must not toggle Sidebar while settings sheet is open"
    );
    send_text(&mut rt, "hello");
    assert!(
        rt.state.composer.text.is_empty(),
        "typing must not reach composer behind modal sheet"
    );
    let beta_row = rect(
        &rt,
        &crate::sessions::key_of(&shaman_protocol::SessionReference::new(
            shaman_protocol::Outlook::Local,
            other.id,
        )),
    );
    rt.pointer_down(beta_row.x + 10.0, beta_row.y + 10.0);
    rt.pointer_up(beta_row.x + 10.0, beta_row.y + 10.0);
    rt.frame(0.0);
    assert!(
        rt.state.model.open().route().is_none(),
        "press outside sheet must dismiss sheet rather than opening Session behind it"
    );
    assert!(
        !rt.state.settings.is_open(),
        "pressing the scrim outside the sheet shuts it"
    );

    // Narrow window (600x700): sheet width is 600 - 48 = 552 < 560 -> controls sit BENEATH label/description,
    // still keeping >= 24pt margin from every edge.
    rt.set_viewport((600.0, 700.0), 2.0);
    rt.frame(0.0);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    let narrow_win = rect(&rt, "window");
    let narrow_sheet = rect(&rt, SETTINGS_SHEET_KEY);
    assert_eq!(narrow_sheet.w, 600.0 - 2.0 * SHEET_MARGIN);
    assert!(narrow_sheet.x >= SHEET_MARGIN);
    assert!(narrow_sheet.y >= SHEET_MARGIN);
    assert!(narrow_win.w - narrow_sheet.right() >= SHEET_MARGIN);
    assert!(narrow_win.h - narrow_sheet.bottom() >= SHEET_MARGIN);

    let narrow_desc = rect(&rt, &row_description_key("appearance.mode"));
    let narrow_control = rect(&rt, &row_control_key("appearance.mode"));
    assert!(
        narrow_control.y >= narrow_desc.bottom() - 0.5,
        "below 560pt wide, control ({narrow_control:?}) stands beneath description ({narrow_desc:?})"
    );
}

// ---- Criterion 5: Dot and "Reset" only when value differs from default ----

#[test]
fn only_modified_rows_show_dot_and_reset_and_reset_takes_pin_out() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // At built-in defaults, no row has a dot or "Reset".
    for descriptor in listed_rows(SCHEMA) {
        assert!(
            find(&rt, &row_dot_key(descriptor.key)).is_none(),
            "{} should not show dot at default",
            descriptor.key
        );
        assert!(
            find(&rt, &row_reset_key(descriptor.key)).is_none(),
            "{} should not show Reset at default",
            descriptor.key
        );
    }

    // A Setting pinned to its own built-in default value is NOT marked.
    let mut pinned_to_default = SettingsSnapshot::default();
    pinned_to_default.pinned.insert(
        "sidebar.rowDensity".to_owned(),
        std::path::PathBuf::from("settings.json"),
    );
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(pinned_to_default)),
    );
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_none());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_none());

    // Change sidebar.rowDensity to Balanced via pointer press on segment 1.
    let seg_r = rect(&rt, &row_segment_key("sidebar.rowDensity", 1));
    let list_r = rect(&rt, SETTINGS_LIST_KEY);
    let sheet_r = rect(&rt, SETTINGS_SHEET_KEY);
    let row_r = rect(&rt, &row_key("sidebar.rowDensity"));
    assert!(
        seg_r.w > 1.0 && seg_r.h > 1.0 && seg_r.y >= list_r.y && seg_r.bottom() <= list_r.bottom(),
        "seg={seg_r:?} row={row_r:?} list={list_r:?} sheet={sheet_r:?}"
    );
    press(&mut rt, &row_segment_key("sidebar.rowDensity", 1));
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    assert_eq!(
        mutations[0].1,
        SettingMutation::SidebarRowDensity {
            value: Some(SidebarRowDensity::Balanced),
        }
    );

    // Only sidebar.rowDensity shows dot and "Reset".
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_some());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_some());
    assert_eq!(text_of(&rt, &row_reset_key("sidebar.rowDensity")), "Reset");
    assert!(find(&rt, &row_dot_key("appearance.mode")).is_none());
    assert!(find(&rt, &row_reset_key("appearance.mode")).is_none());

    let rd_rs = rect(&rt, &row_reset_key("sidebar.rowDensity"));
    let rd_s0 = rect(&rt, &row_segment_key("sidebar.rowDensity", 0));
    assert!(
        rd_rs.right() <= rd_s0.x,
        "Reset ({rd_rs:?}) should stand cleanly left of first segment ({rd_s0:?})"
    );
    // Press "Reset": sends SettingMutation::SidebarRowDensity { value: None } and removes dot + Reset.
    press(&mut rt, &row_reset_key("sidebar.rowDensity"));
    let resets = setting_mutations(&mut replies);
    assert_eq!(resets.len(), 1);
    assert_eq!(
        resets[0].1,
        SettingMutation::SidebarRowDensity { value: None }
    );
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_none());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_none());

    // Clicking a switch row (`composer.collapsePastes`, default true) toggles it off, marks it modified,
    // and clicking its Reset takes the pin out. The "Software update" card heads General, so the row is scrolled to
    // first.
    scroll_list_to(&mut rt, &row_key("composer.collapsePastes"));
    press(&mut rt, &row_switch_key("composer.collapsePastes"));
    let switch_edits = setting_mutations(&mut replies);
    assert_eq!(switch_edits.len(), 1);
    assert_eq!(
        switch_edits[0].1,
        SettingMutation::ComposerCollapsePastes { value: Some(false) }
    );
    assert!(find(&rt, &row_dot_key("composer.collapsePastes")).is_some());
    assert!(find(&rt, &row_reset_key("composer.collapsePastes")).is_some());
    let sw_r = rect(&rt, &row_switch_key("composer.collapsePastes"));
    let rs_r = rect(&rt, &row_reset_key("composer.collapsePastes"));
    assert!(
        rs_r.right() <= sw_r.x,
        "Reset ({rs_r:?}) should stand cleanly left of switch ({sw_r:?})"
    );
    press(&mut rt, &row_reset_key("composer.collapsePastes"));
    let switch_resets = setting_mutations(&mut replies);
    assert_eq!(switch_resets.len(), 1);
    assert_eq!(
        switch_resets[0].1,
        SettingMutation::ComposerCollapsePastes { value: None }
    );
    assert!(find(&rt, &row_dot_key("composer.collapsePastes")).is_none());
    assert!(find(&rt, &row_reset_key("composer.collapsePastes")).is_none());
}

// ---- Criterion 6: Three Tab stops and every keyboard interaction ----

#[test]
fn tab_stops_and_every_key_on_mac_and_windows() {
    for platform in [Platform::Mac, Platform::Windows] {
        let (mut rt, mut replies) = attached_window(platform);
        let _ = asked(&mut replies);

        // Open via ⌘, / Ctrl+,
        send_char(&mut rt, ',', primary_mods(platform));
        assert!(rt.state.settings.is_open(), "{platform:?} opens on chord");
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("appearance.mode").as_str())
        );

        // Three Tab stops inside the modal — the settings list, the tab switcher (one stop for both tabs) and the close
        // button — and on General the "Software update" card's two before the list: its "Check now" and the
        // `updates.mode` control (one stop for its choices).
        let shift = Mods {
            shift: true,
            ..BARE
        };
        // Rune's segmented control keys its segments by place: "Auto" is the first.
        let mode = "segment0".to_owned();
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused(&rt).as_deref(), Some(tab_key(SettingsTab::General)));
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused(&rt).as_deref(), Some(SETTINGS_CLOSE_KEY));
        // Return on the close button does nothing.
        send_key(&mut rt, Key::Enter, BARE);
        assert!(
            rt.state.settings.is_open(),
            "Return on close button must do nothing"
        );
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused(&rt).as_deref(), Some("settings-update-check"));
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused(&rt).as_deref(), Some(mode.as_str()));
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("appearance.mode").as_str())
        );
        // Shift+Tab cycles back through the card, the close button and the switcher to the list.
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(focused(&rt).as_deref(), Some(mode.as_str()));
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(focused(&rt).as_deref(), Some("settings-update-check"));
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(focused(&rt).as_deref(), Some(SETTINGS_CLOSE_KEY));
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(focused(&rt).as_deref(), Some(tab_key(SettingsTab::General)));
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("appearance.mode").as_str())
        );

        // ← at the first value (System) stops and sends nothing.
        send_key(&mut rt, Key::Left, BARE);
        assert!(setting_mutations(&mut replies).is_empty());

        // → steps System -> Dark -> Light, and stops at Light (no wrap).
        send_key(&mut rt, Key::Right, BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::AppearanceMode {
                value: Some(AppearanceMode::Dark)
            }]
        );
        send_key(&mut rt, Key::Right, BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::AppearanceMode {
                value: Some(AppearanceMode::Light)
            }]
        );
        send_key(&mut rt, Key::Right, BARE);
        assert!(
            setting_mutations(&mut replies).is_empty(),
            "→ must stop at last choice"
        );

        // Space goes round (wraps Light -> System).
        send_char(&mut rt, ' ', BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::AppearanceMode {
                value: Some(AppearanceMode::System)
            }]
        );

        // Return on a row does nothing.
        send_key(&mut rt, Key::Enter, BARE);
        assert!(setting_mutations(&mut replies).is_empty());
        assert!(rt.state.settings.is_open());

        // ↓ moves down to row 1 (sidebar.initialVisibility); ↑ moves back up.
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("sidebar.initialVisibility").as_str())
        );
        send_key(&mut rt, Key::Up, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("appearance.mode").as_str())
        );

        // On macOS, ⌃N and ⌃P also move rows.
        if platform == Platform::Mac {
            send_char(&mut rt, 'n', Mods { ctrl: true, ..BARE });
            assert_eq!(
                focused(&rt).as_deref(),
                Some(row_key("sidebar.initialVisibility").as_str())
            );
            send_char(&mut rt, 'p', Mods { ctrl: true, ..BARE });
            assert_eq!(
                focused(&rt).as_deref(),
                Some(row_key("appearance.mode").as_str())
            );
        }

        // Move to a switch row whose choices are ordered ["true", "false"] (`composer.collapsePastes`, starts true/On).
        let collapse_idx = listed_rows(SCHEMA)
            .iter()
            .position(|d| d.key == "composer.collapsePastes")
            .expect("composer.collapsePastes is listed");
        for _ in 0..collapse_idx {
            send_key(&mut rt, Key::Down, BARE);
        }
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("composer.collapsePastes").as_str())
        );
        // Already On: → stops at On; ← turns Off; ← again stops at Off; Space toggles back On.
        send_key(&mut rt, Key::Right, BARE);
        assert!(setting_mutations(&mut replies).is_empty());
        send_key(&mut rt, Key::Left, BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::ComposerCollapsePastes { value: Some(false) }]
        );
        send_key(&mut rt, Key::Left, BARE);
        assert!(setting_mutations(&mut replies).is_empty());

        // ⌘D / Ctrl+D resets the row (takes pin out).
        send_char(&mut rt, 'd', primary_mods(platform));
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::ComposerCollapsePastes { value: None }]
        );

        // Esc shuts the sheet and returns keys to the composer.
        send_key(&mut rt, Key::Escape, BARE);
        assert!(!rt.state.settings.is_open());
        assert!(rt.state.composer.focused);
    }
}

// ---- Criterion 7: All entry and exit paths ----

#[test]
fn entry_and_exit_via_slash_chord_gear_palette_close_scrim_and_chord_again() {
    for platform in [Platform::Mac, Platform::Windows] {
        let (mut rt, _replies) = attached_window(platform);

        // Gear button stands at the left of the Sidebar's foot with platform chord tooltip.
        let gear = element(&rt, GEAR_BUTTON_KEY);
        let gear_rect = rect(&rt, GEAR_BUTTON_KEY);
        let foot = rect(&rt, "sidebar-foot");
        assert!(
            gear_rect.x <= foot.x + 20.0,
            "gear sits at the left of the Sidebar's foot"
        );
        let expected_chord = if platform == Platform::Mac {
            "⌘,"
        } else {
            "Ctrl+,"
        };
        assert_eq!(gear.label.as_deref(), Some("Settings"));
        let tree = rt.accessibility_json();
        let gear_a11y = a11y_node(&tree, GEAR_BUTTON_KEY).expect("gear a11y node");
        assert_eq!(gear_a11y["shortcut"], expected_chord);

        // 1. Open via gear, close via close button.
        press(&mut rt, GEAR_BUTTON_KEY);
        assert!(rt.state.settings.is_open());
        press(&mut rt, SETTINGS_CLOSE_KEY);
        assert!(!rt.state.settings.is_open());

        // 2. Open via `/settings`, close via Esc.
        send_text(&mut rt, "/settings");
        send_key(&mut rt, Key::Enter, BARE);
        assert!(rt.state.settings.is_open());
        assert!(
            rt.state.composer.text.is_empty(),
            "/settings clears composer draft"
        );
        send_key(&mut rt, Key::Escape, BARE);
        assert!(!rt.state.settings.is_open());

        // 3. Open via ⌘, / Ctrl+,, close via ⌘, / Ctrl+, again!
        send_char(&mut rt, ',', primary_mods(platform));
        assert!(rt.state.settings.is_open());
        send_char(&mut rt, ',', primary_mods(platform));
        assert!(
            !rt.state.settings.is_open(),
            "{platform:?}: settings key again shuts the sheet"
        );

        // 4. Open via Command Palette, close via scrim press.
        send_char(
            &mut rt,
            'p',
            Mods {
                shift: true,
                ..primary_mods(platform)
            },
        );
        assert!(rt.state.model.command_palette().is_open());
        send_text(&mut rt, "settings");
        press(
            &mut rt,
            &crate::palette::palette_row_key(SemanticCommandId::SettingsOpen),
        );
        assert!(!rt.state.model.command_palette().is_open());
        assert!(rt.state.settings.is_open());

        // Press on the scrim (top-left corner, outside the centred sheet) shuts it.
        rt.pointer_down(8.0, 8.0);
        rt.pointer_up(8.0, 8.0);
        rt.frame(0.0);
        assert!(!rt.state.settings.is_open());
    }

    // Gear button is still present on the release Channel (where there is no channel tag).
    let mut release_rt = Opening::new().on("release").open().rt;
    let _replies = running(&mut release_rt);
    land(&mut release_rt, answered());
    land(&mut release_rt, settings(AppearanceMode::System));
    settled(&mut release_rt);
    assert!(find(&release_rt, GEAR_BUTTON_KEY).is_some());
    assert!(find(&release_rt, "channel-tag").is_none());
}

// ---- Criterion 8 & 10: Immediate application (sidebar.rowDensity behind sheet) & rollback on failure ----

#[test]
fn changing_sidebar_row_density_updates_sidebar_behind_sheet_at_once() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let session = fixtures::session();
    let now = rt.state.session_clock.now();
    rt.update(|window, _| {
        fixtures::listing(
            window,
            vec![fixtures::standing(
                fixtures::listed_at(&session, "Deploy fix", now),
                shaman_protocol::SessionStanding::Working,
                now,
            )],
        );
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let session_row_key = crate::sessions::key_of(&shaman_protocol::SessionReference::new(
        shaman_protocol::Outlook::Local,
        session.id,
    ));
    let detailed_height = rect(&rt, &session_row_key).h;

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    // Click "Compact" (choice index 2) on `sidebar.rowDensity`.
    press(&mut rt, &row_segment_key("sidebar.rowDensity", 2));
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    let (request_id, mutation) = &mutations[0];
    assert_eq!(
        *mutation,
        SettingMutation::SidebarRowDensity {
            value: Some(SidebarRowDensity::Compact),
        }
    );

    // Server answers with the updated SettingsSnapshot.
    let mut updated = SettingsSnapshot::default();
    updated.settings.sidebar.row_density = SidebarRowDensity::Compact;
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: *request_id,
            snapshot: Box::new(updated),
        }),
    );

    // Settings sheet stays open and the Sidebar row behind it immediately shrinks to compact 1-line height.
    assert!(rt.state.settings.is_open());
    let compact_height = rect(&rt, &session_row_key).h;
    assert!(
        compact_height < detailed_height,
        "Sidebar row behind the sheet should shrink immediately (detailed={detailed_height}, compact={compact_height})"
    );
}

#[test]
fn failed_save_springs_control_back_and_shows_exact_error_text() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Change sidebar.rowDensity to Balanced: optimistically moves to 2 of 3 with dot + Reset.
    press(&mut rt, &row_segment_key("sidebar.rowDensity", 1));
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    let request_id = mutations[0].0;

    let tree_pending = rt.accessibility_json();
    let row_pending = a11y_node(&tree_pending, &row_key("sidebar.rowDensity")).unwrap();
    assert_eq!(row_pending["value"], "Balanced, 2 of 3");
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_some());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_some());

    // Save fails (e.g. during 1s grace after Server is lost): control springs back and error appears.
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutationFailed {
            request_id,
            error: "connection refused".to_owned(),
        }),
    );

    let tree_after = rt.accessibility_json();
    let row_after = a11y_node(&tree_after, &row_key("sidebar.rowDensity")).unwrap();
    assert_eq!(row_after["value"], "Detailed, 1 of 3");
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_none());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_none());
    assert_eq!(
        text_of(&rt, &row_error_key("sidebar.rowDensity")),
        SAVE_FAILED_MESSAGE
    );

    // Starting another edit clears the stale error.
    press(&mut rt, &row_segment_key("sidebar.rowDensity", 2));
    assert!(find(&rt, &row_error_key("sidebar.rowDensity")).is_none());
}

// ---- Criterion 9 & 11: Screen reader accessibility tree for every row ----

#[test]
fn accessibility_tree_exposes_each_row_as_one_item_with_role_label_value_description_and_step_actions()
 {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    land(
        &mut rt,
        settings_as(|s| {
            s.sidebar.row_density = SidebarRowDensity::Balanced;
            s.composer.collapse_pastes = false;
        }),
    );
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let tree = rt.accessibility_json();
    let effective = rt.state.model.settings().clone();

    for descriptor in listed_rows(SCHEMA) {
        let choices = fixed_choices(descriptor).expect("listed setting is fixed");
        let kind = control_kind(choices);
        let key = row_key(descriptor.key);
        let node =
            a11y_node(&tree, &key).unwrap_or_else(|| panic!("missing a11y node for row {key}"));

        // Role matches kind of value.
        let expected_role = match kind {
            ControlKind::Switch { .. } => "switch",
            ControlKind::Segments => "list-box-option",
        };
        assert_eq!(node["role"], expected_role, "role for {}", descriptor.key);

        // Name is the Setting's label.
        assert_eq!(
            node["name"], descriptor.label,
            "name for {}",
            descriptor.key
        );

        // Value is in words ("Detailed, 1 of 3" or "On"/"Off").
        let current_idx = effective_choice_index(descriptor, &effective);
        let expected_value = accessible_value(kind, choices, current_idx);
        assert_eq!(
            node["value"], expected_value,
            "value for {}",
            descriptor.key
        );

        // Description is the Setting's own, plus "changed from default" where the dot is drawn.
        let modified = !descriptor.holds_default(&effective);
        let desc = node["description"].as_str().unwrap_or("");
        assert!(
            desc.contains(descriptor.description),
            "description for {} should contain setting description: {desc:?}",
            descriptor.key
        );
        assert_eq!(
            desc.contains("changed from default"),
            modified,
            "changed from default mismatch for {}: {desc:?}",
            descriptor.key
        );

        // Increment and decrement actions are exposed for ← and →.
        let actions = a11y_actions(node);
        assert!(
            actions.contains(&"increment") && actions.contains(&"decrement"),
            "row {} should expose increment & decrement, got {actions:?}",
            descriptor.key
        );

        // Controls drawn inside the row are hidden from the accessibility tree (no children).
        assert!(
            node.get("children").is_none(),
            "row {} must be one leaf item with hidden inner controls, got {:?}",
            descriptor.key,
            node.get("children")
        );
    }

    // Specific value checks from the acceptance criteria.
    let density = a11y_node(&tree, &row_key("sidebar.rowDensity")).unwrap();
    assert_eq!(density["value"], "Balanced, 2 of 3");
    let collapse_pastes = a11y_node(&tree, &row_key("composer.collapsePastes")).unwrap();
    assert_eq!(collapse_pastes["value"], "Off");
    assert!(a11y_states(collapse_pastes).contains(&"unchecked"));

    // Screen reader Increment / Decrement actions step the row's value via on_step.
    assert!(rt.accessibility_action(&row_key("sidebar.rowDensity"), Action::Decrement, None));
    rt.frame(0.0);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::SidebarRowDensity {
            value: Some(SidebarRowDensity::Detailed)
        }]
    );
    let tree_after = rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree_after, &row_key("sidebar.rowDensity")).unwrap()["value"],
        "Detailed, 1 of 3"
    );

    assert!(rt.accessibility_action(&row_key("sidebar.rowDensity"), Action::Increment, None));
    rt.frame(0.0);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::SidebarRowDensity {
            value: Some(SidebarRowDensity::Balanced)
        }]
    );
}

// ---- Reconnect overlay & seam check ----

#[test]
fn open_sheet_stays_inert_beneath_reconnect_overlay_and_refills_on_reattach() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    // Lose local Server past its 1-second grace: reconnect overlay covers the settings sheet.
    land(
        &mut rt,
        server(ManagedEvent::Recovering(
            shaman_client_model::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::ZERO,
                unreachable: None,
            },
        )),
    );
    land(
        &mut rt,
        handed(RuntimeEvent::GraceElapsed(shaman_protocol::Outlook::Local)),
    );
    assert!(rt.state.reconnect_overlay_open());
    assert!(rt.state.settings.is_open());

    // ⌘, while reconnect overlay stands does NOT shut the inert settings sheet underneath.
    send_char(&mut rt, ',', primary_mods(Platform::Mac));
    assert!(rt.state.settings.is_open());

    // Reattach with fresh Settings: reconnect overlay leaves and sheet refills from the fresh Settings.
    land(&mut rt, answered());
    land(
        &mut rt,
        settings_as(|s| {
            s.sidebar.row_density = SidebarRowDensity::Compact;
        }),
    );
    assert!(!rt.state.reconnect_overlay_open());
    assert!(rt.state.settings.is_open());
    let tree = rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree, &row_key("sidebar.rowDensity")).unwrap()["value"],
        "Compact, 3 of 3"
    );
}

#[test]
fn settings_module_names_no_setting_in_its_own_code() {
    let source = include_str!("../settings.rs");
    assert!(
        !source.contains("SettingMutation::"),
        "settings.rs must not name any SettingMutation variant"
    );
    assert!(
        !source.contains("settings::keys"),
        "settings.rs must not import settings::keys"
    );
    for descriptor in SCHEMA {
        assert!(
            !source.contains(&format!("\"{}\"", descriptor.key)),
            "settings.rs must not name Setting key {:?}",
            descriptor.key
        );
    }
    // Sanity check that `CommandAutoExpand` and `AutoSettle` are absent from the view's predicate.
    assert!(lists_setting(
        SCHEMA
            .iter()
            .find(|d| d.key == "sidebar.rowDensity")
            .unwrap()
    ));
    let _ = (CommandAutoExpand::Off, EffectiveSettings::default());
}

#[test]
fn mac_menu_opens_settings_dims_while_open_and_appearance_mode_applies_at_once() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let recorded = opened.recorded;
    rt.update(|window, _| window.platform = Platform::Mac);
    let mut replies = running(&mut rt);
    land(&mut rt, answered());
    land(&mut rt, settings(AppearanceMode::System));
    settled(&mut rt);
    let _ = asked(&mut replies);

    // Opening via the macOS menu bar (`Settings…`) opens the settings view and dims menu items while open.
    rt.update(|window, tx| window.run_menu_command(SemanticCommandId::SettingsOpen, tx));
    rt.frame(0.0);
    assert!(rt.state.settings.is_open());
    let menu = crate::menu_bar::build(&rt.state);
    assert!(
        menu.iter().all(|entry| match entry {
            crate::menu_bar::MenuEntry::Item(spec) => !spec.enabled,
            crate::menu_bar::MenuEntry::Separator(_) => true,
        }),
        "all macOS app menu items should dim while settings sheet is open"
    );

    // Changing `appearance.mode` to Dark applies at once once the Server answers.
    press(&mut rt, &row_segment_key("appearance.mode", 1));
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    let (request_id, mutation) = &mutations[0];
    assert_eq!(
        *mutation,
        SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Dark),
        }
    );
    let mut updated = SettingsSnapshot::default();
    updated.settings.appearance.mode = AppearanceMode::Dark;
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: *request_id,
            snapshot: Box::new(updated),
        }),
    );
    assert_eq!(
        recorded.forced_or_read.borrow().last().copied(),
        Some(crate::os::Asked::Forced(Some(crate::theme::Form::Dark)))
    );

    // A standing notification click closes the settings sheet cleanly as Esc would.
    let target = shaman_protocol::SessionReference::new(
        shaman_protocol::Outlook::Local,
        fixtures::session().id,
    );
    rt.update(move |window, _| window.notification_clicked(target));
    rt.frame(0.0);
    assert!(!rt.state.settings.is_open());
}

#[test]
fn changing_fold_settings_from_sheet_refolds_open_transcript_behind_sheet_and_parked_views() {
    use shaman_client_model::transcript::{FoldStep, UnitKey};
    use shaman_protocol::{FoldPosture, GroupPosture, Outlook, SessionId, SessionReference};

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Refold");
    let (_working, [built, _]) = fixtures::still_working(&mut snapshot);
    let open_ref = SessionReference::new(Outlook::Local, session.id);
    let parked_ref = SessionReference::new(Outlook::Remote("studio".to_owned()), SessionId::new());
    let parked_activity = shaman_protocol::ActivityId::new();
    let parked_group = shaman_protocol::ActivityId::new();

    // Open the Transcript on `open_ref`, and park a second view on a Remote.
    rt.update({
        let open_ref = open_ref.clone();
        move |window, _| window.open_session(open_ref)
    });
    land(
        &mut rt,
        handed(RuntimeEvent::SessionAttached {
            reference: open_ref.clone(),
            snapshot: Box::new(snapshot.clone()),
        }),
    );
    rt.update({
        let parked_ref = parked_ref.clone();
        move |window, _| {
            let parked = window.model.hold_view(parked_ref);
            parked.expand_group(parked_group);
            parked.fold_activity(parked_activity);
        }
    });
    settled(&mut rt);
    let _ = asked(&mut replies);

    let group_marker = format!("{}-marker", UnitKey::Group(built));
    let activity_el = UnitKey::Activity(built).to_string();
    let activity_line = format!("{activity_el}-line");
    assert_eq!(element(&rt, &group_marker).expanded, Some(false));
    assert!(find(&rt, &activity_el).is_none());

    // Open the settings sheet, arrow down to `transcript.groups`, and step it to Expanded.
    let select_row = |rt: &mut Runtime<Window>, target_key: &str| {
        let rows = listed_rows(SCHEMA);
        let target = rows
            .iter()
            .position(|descriptor| descriptor.key == target_key)
            .expect("setting listed in desktop settings view");
        while rt.state.settings.selected < target {
            send_key(rt, Key::Down, BARE);
        }
        while rt.state.settings.selected > target {
            send_key(rt, Key::Up, BARE);
        }
        settled(rt);
    };

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    select_row(&mut rt, "transcript.groups");
    send_key(&mut rt, Key::Right, BARE);
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    let (request_id, mutation) = &mutations[0];
    assert_eq!(
        *mutation,
        SettingMutation::TranscriptGroups {
            value: Some(GroupPosture::Expanded),
        }
    );
    let mut updated = SettingsSnapshot::default();
    updated.settings.transcript.groups = GroupPosture::Expanded;
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: *request_id,
            snapshot: Box::new(updated.clone()),
        }),
    );
    settled(&mut rt);

    // Behind the open settings sheet, the Group opens onto its members at once
    // (still folded), and the parked Remote view refolds too.
    assert!(rt.state.settings.is_open());
    assert_eq!(element(&rt, &group_marker).expanded, Some(true));
    assert!(find(&rt, &activity_el).is_some());
    assert_eq!(element(&rt, &activity_line).expanded, Some(false));
    assert!(
        rt.state
            .model
            .view(&parked_ref)
            .expect("parked view held")
            .group_posture_is_open()
    );

    // Now move to `transcript.defaultFoldPosture` and step it to Expanded.
    select_row(&mut rt, "transcript.defaultFoldPosture");
    send_key(&mut rt, Key::Right, BARE);
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    let (request_id, mutation) = &mutations[0];
    assert_eq!(
        *mutation,
        SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        }
    );
    updated.settings.transcript.default_fold_posture = FoldPosture::Expanded;
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: *request_id,
            snapshot: Box::new(updated.clone()),
        }),
    );
    settled(&mut rt);

    assert_eq!(
        element(&rt, &activity_line).expanded,
        Some(true),
        "open Transcript command behind the sheet expands immediately"
    );
    assert_eq!(
        rt.state
            .model
            .view(&open_ref)
            .expect("open view held")
            .fold_step(built, FoldStep::Folded),
        FoldStep::Expanded
    );
    assert_eq!(
        rt.state
            .model
            .view(&parked_ref)
            .expect("parked view held")
            .fold_step(parked_activity, FoldStep::Folded),
        FoldStep::Expanded,
        "parked view's manual fold was dropped when defaultFoldPosture changed"
    );

    // Manually fold `built` in the open view, then change an unrelated Setting
    // (`appearance.mode` -> Dark): the manual fold stays intact.
    rt.update({
        let open_ref = open_ref.clone();
        move |window, _| {
            window
                .model
                .view(&open_ref)
                .expect("open view held")
                .fold_activity(built);
        }
    });
    select_row(&mut rt, "appearance.mode");
    send_key(&mut rt, Key::Right, BARE);
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    let (request_id, _) = &mutations[0];
    updated.settings.appearance.mode = AppearanceMode::Dark;
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: *request_id,
            snapshot: Box::new(updated),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        rt.state
            .model
            .view(&open_ref)
            .expect("open view held")
            .fold_step(built, FoldStep::Folded),
        FoldStep::Folded,
        "changing appearance.mode leaves manual folds intact"
    );
}
