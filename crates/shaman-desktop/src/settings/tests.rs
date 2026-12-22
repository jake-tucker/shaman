use std::net::{IpAddr, Ipv4Addr};

use rune::{Key, KeyEvent, Mods, Runtime, accesskit::Action};
use serde_json::Value;
use shaman_client_model::events::ManagedEvent;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AppearanceMode, AutoReclaim, AutoSettle, CommandAutoExpand, EffectiveSettings,
    PenaltyThreshold, SettingMutation, SettingScope, SettingsSnapshot, SidebarRowDensity,
    settings::{
        NumericSettingChoice, SCHEMA, SettingChoice, SettingChoiceSurface, SettingDescriptor,
        SettingGroup, SettingValues, SidekickAccess,
    },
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
    crate::testing::access_snapshot(&mut rt);
    land(&mut rt, settings(AppearanceMode::System));
    settled(&mut rt);
    (rt, replies)
}

/// Wheels the settings list until the row keyed `key` stands wholly within it.
pub(super) fn scroll_list_to(rt: &mut Runtime<Window>, key: &str) {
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

use crate::testing::{a11y_node, a11y_states};

fn a11y_actions(node: &Value) -> Vec<&str> {
    node.get("actions")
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
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ComposerCollapsePastes { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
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
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "alpha_mode",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Detailed),
                },
            },
            SettingChoice {
                value: "beta_mode",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Balanced),
                },
            },
            SettingChoice {
                value: "gamma_mode",
                plain: None,
                needs_remote: false,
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
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceShowIcons { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceShowIcons { value: Some(true) },
            },
        ]),
        reset: SettingMutation::AppearanceShowIcons { value: None },
    },
    // Test-only Server Setting -> included in General as a Fixed Server Setting.
    SettingDescriptor {
        key: "test.serverOnly",
        label: "Server only",
        description: "Server scoped setting",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingEnabled { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingEnabled { value: Some(true) },
            },
        ]),
        reset: SettingMutation::ServingEnabled { value: None },
    },
    // Test-only Open (AgentSelection) Setting -> listed with its trailing "Model" segment (#1021).
    SettingDescriptor {
        key: "test.openAgentSelection",
        label: "Agent selection setting",
        description: "Takes an agent selection",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "an agent selection",
            spell: |_| "none".to_owned(),
            chosen_at: Some(SettingChoiceSurface::AgentSelection {
                current: |_| None,
                pin: |value| SettingMutation::DerivationErrand {
                    value: Some(shaman_protocol::DerivationErrand::Pinned(value)),
                },
            }),
        },
        reset: SettingMutation::DerivationErrand { value: None },
    },
    // Test-only Open Setting with neither named choices nor a choice surface -> stays omitted.
    SettingDescriptor {
        key: "test.openUnlisted",
        label: "Unlisted open setting",
        description: "No desktop control surface",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "a free-form value",
            spell: |_| "none".to_owned(),
            chosen_at: None,
        },
        reset: SettingMutation::DerivationErrand { value: None },
    },
    // Test-only synthetic pure Numeric Setting with a custom unit preview (borrowing ServingPort).
    SettingDescriptor {
        key: "test.novelNumeric",
        label: "Novel threshold",
        description: "A synthetic pure numeric setting with unit preview",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "an integer from 10 to 999",
            spell: |settings| format!("{} widgets", settings.serving.port),
            chosen_at: Some(SettingChoiceSurface::Numeric(NumericSettingChoice::new(
                "Widgets",
                |settings| u64::from(settings.serving.port),
                |input| {
                    input
                        .parse::<u64>()
                        .ok()
                        .filter(|&n| (10..=999).contains(&n))
                        .ok_or("enter 10 to 999 widgets")
                },
                |n| format!("{n} widgets"),
                |n| SettingMutation::ServingPort {
                    value: Some(n as u16),
                },
            ))),
        },
        reset: SettingMutation::ServingPort { value: None },
    },
];

#[test]
fn schema_driven_filtering_shows_test_only_settings_with_right_controls_and_omits_unread() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    land(
        &mut rt,
        settings_as(|s| {
            s.serving.port = 42;
        }),
    );
    rt.update(|window, tx| {
        window.settings.set_schema(TEST_ONLY_SCHEMA);
        window.open_settings(tx);
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // On General: the desktop-offered Fixed toggle, Fixed Server toggle, and synthetic pure Numeric all appear.
    assert!(find(&rt, &row_key("test.desktopToggle")).is_some());
    assert!(find(&rt, &row_switch_key("test.desktopToggle")).is_some());
    assert!(find(&rt, &row_segment_key("test.desktopToggle", 0)).is_none());

    assert!(find(&rt, &row_key("test.serverOnly")).is_some());
    assert!(find(&rt, &row_switch_key("test.serverOnly")).is_some());

    assert!(find(&rt, &row_key("test.novelNumeric")).is_some());
    assert!(find(&rt, &row_numeric_input_key("test.novelNumeric")).is_some());
    assert_eq!(
        text_of(&rt, &row_numeric_preview_key("test.novelNumeric")),
        "42 widgets"
    );

    // AgentSelection Open Settings now appear with their trailing "Model" segment (#1021).
    assert!(find(&rt, &row_key("test.openAgentSelection")).is_some());
    assert_eq!(
        text_of(&rt, &row_segment_key("test.openAgentSelection", 0)),
        "Model"
    );

    // Unread (TUI-only) and Open Settings with neither named choices nor a choice surface stay absent.
    assert!(find(&rt, &row_key("test.tuiOnly")).is_none());
    assert!(find(&rt, &row_key("test.openUnlisted")).is_none());

    // Synthetic pure Numeric validates, previews live, and commits with zero per-Setting UI code.
    press(&mut rt, &row_numeric_input_key("test.novelNumeric"));
    send_key(&mut rt, Key::Backspace, BARE);
    send_key(&mut rt, Key::Backspace, BARE);
    send_text(&mut rt, "5");
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        text_of(&rt, &row_error_key("test.novelNumeric")),
        "enter 10 to 999 widgets"
    );
    assert!(setting_mutations(&mut replies).is_empty());

    send_text(&mut rt, "0");
    assert_eq!(
        text_of(&rt, &row_numeric_preview_key("test.novelNumeric")),
        "50 widgets"
    );
    send_key(&mut rt, Key::Enter, BARE);
    assert!(find(&rt, &row_error_key("test.novelNumeric")).is_none());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::ServingPort { value: Some(50) }]
    );

    // Accessibility values reflect words derived from Config Document spelling and numeric spelling.
    let tree = rt.accessibility_json();
    let toggle = a11y_node(&tree, &row_key("test.desktopToggle")).expect("toggle a11y node");
    assert_eq!(toggle["role"], "switch");
    assert_eq!(toggle["name"], "Desktop toggle");
    assert_eq!(toggle["value"], "On");
    let novel = a11y_node(&tree, &row_key("test.novelNumeric")).expect("novel numeric a11y node");
    assert_eq!(novel["role"], "list-box-option");
    assert_eq!(novel["value"], "50 widgets");

    // Switch to Experimental group via the category rail to see the 3-choice test setting.
    press(&mut rt, &nav_key(SettingGroup::Experimental));
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::Experimental)),
        "Experimental"
    );
    assert!(find(&rt, &row_key("test.desktopModes")).is_some());
    assert!(find(&rt, &row_switch_key("test.desktopModes")).is_none());
    assert!(find(&rt, &row_segment_key("test.desktopModes", 0)).is_some());
    assert!(find(&rt, &row_segment_key("test.desktopModes", 1)).is_some());
    assert!(find(&rt, &row_segment_key("test.desktopModes", 2)).is_some());

    let exp_tree = rt.accessibility_json();
    let modes = a11y_node(&exp_tree, &row_key("test.desktopModes")).expect("modes a11y node");
    assert_eq!(modes["role"], "list-box-option");
    assert_eq!(modes["name"], "Desktop modes");
    assert_eq!(modes["value"], "Alpha mode, 1 of 3");
}

// ---- Criterion 2: All 9 groups, all Fixed Server Settings, no TUI-only Settings, no foot note ----

#[test]
fn real_schema_lists_all_nine_groups_and_all_desktop_fixed_client_and_server_settings() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // All 9 groups appear in the category rail in PANEL_GROUPS order with sentence-cased labels.
    let rail_labels: Vec<String> = PANEL_GROUPS
        .iter()
        .map(|&group| text_of(&rt, &nav_key(group)))
        .collect();
    assert_eq!(
        rail_labels,
        vec![
            "General",
            "Providers",
            "Integrations",
            "Appearance",
            "Transcript",
            "Source control",
            "Orchestration",
            "Remote access",
            "Experimental",
        ]
    );

    // Every group but Providers and Integrations, whose tabs are their own, lists its Fixed Client & Server Settings
    // and omits the bottom footer bar.
    let mut all_seen = std::collections::BTreeSet::new();
    for &group in &PANEL_GROUPS {
        if is_master_detail(group) {
            assert!(group_rows(SCHEMA, group).is_empty());
            continue;
        }
        press(&mut rt, &nav_key(group));
        assert_eq!(
            text_of(&rt, &group_key(group)),
            if group == SettingGroup::RemoteAccess {
                "Remote access · This machine"
            } else {
                group.label()
            }
        );
        assert!(
            find(&rt, SETTINGS_FOOT_KEY).is_none(),
            "group {group:?} must omit the footer bar"
        );
        let expected = group_rows(SCHEMA, group);
        assert!(
            !expected.is_empty(),
            "every group of rows has at least one Fixed Setting: {group:?}"
        );
        for descriptor in &expected {
            assert!(
                find(&rt, &row_key(descriptor.key)).is_some(),
                "missing row {} in {group:?}",
                descriptor.key
            );
            assert!(
                all_seen.insert(descriptor.key),
                "setting {} appeared in more than one group",
                descriptor.key
            );
        }
    }

    // Total non-Providers listed Settings offered to Desktop: 46 (30 Fixed + 4 pure Numeric + 5 hybrid Numeric +
    // serving.bindAddress + 3 TextList + 2 Text + 1 AgentSelection, including worktree.newForIssues, visuals.display,
    // visuals.previewBrowser, serving.udpPort, serving.hostnames, serving.discovery, networkMap.tailscale, and
    // interactive_pairing).
    assert_eq!(all_seen.len(), 46);

    // All Fixed Server and Desktop visual Settings plus the 4 pure Numeric, 5 hybrid Numeric, serving.bindAddress,
    // 3 TextList, and AgentSelection Open Settings are present.
    for expected_key in [
        "derivation.errand",
        "visuals.display",
        "visuals.previewBrowser",
        "broker.enabled",
        "broker.crossWorkspaceSubagents",
        "broker.forgeWrites",
        "broker.subagentInactivityTimeout",
        "broker.maxDepth",
        "broker.maxConcurrentSubagents",
        "serving.enabled",
        "serving.listener",
        "serving.port",
        "serving.udpPort",
        "serving.bindAddress",
        "serving.relays",
        "serving.hostnames",
        "serving.discovery",
        "server.description",
        "workspace.roots",
        "provider.copilot.fusionTiers",
        "compaction.scheduled.enabled",
        "compaction.scheduled.minimumPenalty",
        "compaction.scheduled.sessions",
        "transcript.commandAutoExpand",
        "sidebar.autoSettle",
        "worktree.autoReclaim",
    ] {
        assert!(
            all_seen.contains(expected_key),
            "missing Desktop Setting {expected_key}"
        );
    }

    // Mutate Fixed Server Settings in Orchestration and Experimental to verify end-to-end wiring.
    press(&mut rt, &nav_key(SettingGroup::Orchestration));
    press(&mut rt, &row_switch_key("broker.enabled"));
    let orch_edits = setting_mutations(&mut replies);
    assert_eq!(orch_edits.len(), 1);
    assert_eq!(
        orch_edits[0].1,
        SettingMutation::BrokerEnabled { value: Some(false) }
    );

    press(&mut rt, &nav_key(SettingGroup::Experimental));
    press(&mut rt, &row_switch_key("compaction.scheduled.enabled"));
    let exp_edits = setting_mutations(&mut replies);
    assert_eq!(exp_edits.len(), 1);
    assert_eq!(
        exp_edits[0].1,
        SettingMutation::CompactionScheduledEnabled { value: Some(true) }
    );

    // All 8 TUI-only Settings stay excluded across every group.
    for tui_only in [
        "appearance.theme",
        "appearance.landingPage",
        "appearance.showIcons",
        "transcript.imagePreviews",
        "session.contentWidth",
        "sidebar.initialWidth",
        "aside.initialWidth",
        "textSelection.copy",
    ] {
        assert!(
            !all_seen.contains(tui_only),
            "TUI-only setting {tui_only} must not appear in desktop settings"
        );
    }

    // Config Document spelling -> words (e.g. `current_workspace` -> "Current workspace").
    press(&mut rt, &nav_key(SettingGroup::General));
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
        !control_text.contains("This machine"),
        "one machine is nothing to choose with no remote paired: {control_text:?}"
    );

    let row = group_rows(rt.state.settings.schema, SettingGroup::General)
        .iter()
        .position(|descriptor| descriptor.key == "sidebar.initialScope")
        .expect("the sidebar scope is a general setting");
    rt.update(move |window, tx| window.step_setting_value(row, 1, tx));
    settled(&mut rt);
    let tree = rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree, &row_key("sidebar.initialScope")).expect("the row")["value"],
        "Current workspace, 2 of 2",
        "a step passes over what is not offered"
    );

    rt.update(|window, _| {
        fixtures::remotes(
            window,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
    });
    settled(&mut rt);
    let control_text = text_of(&rt, &row_control_key("sidebar.initialScope"));
    assert!(
        control_text.contains("This machine"),
        "expected 'This machine' in {control_text:?}"
    );
}

// ---- Criteria 3 & 4: Geometry, margin >= 24, responsive < 560 stacked layout, and modality ----

#[test]
fn sheet_geometry_margin_responsive_stacking_and_modality() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let session = fixtures::session();
    let other = fixtures::session();
    let now = rt.state.sidebar.clock.now();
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

    // Open at default 1280x800: sheet is 920x680pt, >= 24pt from all edges, vertical rail 196pt, controls BESIDE text.
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    let win = rect(&rt, "window");
    let sheet = rect(&rt, SETTINGS_SHEET_KEY);
    assert_eq!((sheet.w, sheet.h), (SHEET_MAX_WIDTH, SHEET_MAX_HEIGHT));
    assert!(sheet.x >= SHEET_MARGIN);
    assert!(sheet.y >= SHEET_MARGIN);
    assert!(win.w - sheet.right() >= SHEET_MARGIN);
    assert!(win.h - sheet.bottom() >= SHEET_MARGIN);

    let rail = rect(&rt, SETTINGS_RAIL_KEY);
    assert_eq!(rail.w, RAIL_WIDTH);

    let label = rect(&rt, &row_label_key("updates.mode"));
    let control = rect(&rt, &row_control_key("updates.mode"));
    assert!(
        control.x > label.right(),
        "at 920pt wide, control ({control:?}) sits beside label ({label:?})"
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
            shaman_protocol::Origin::Local,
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

    // Narrow window (600x700): sheet width is 600 - 48 = 552 < 560 -> fixed 44pt pill strip + stacked controls,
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
    assert_eq!(rect(&rt, SETTINGS_RAIL_KEY).h, PILL_STRIP_HEIGHT);

    let narrow_desc = rect(&rt, &row_description_key("updates.mode"));
    let narrow_control = rect(&rt, &row_control_key("updates.mode"));
    assert!(
        narrow_control.y >= narrow_desc.bottom() - 0.5,
        "below 560pt wide, control ({narrow_control:?}) stands beneath description ({narrow_desc:?})"
    );
}

// ---- Criterion 5: Pinned dot, "Reset", and rail pinned counts from ClientModel's pinned map ----

#[test]
fn pinned_rows_including_pinned_to_default_show_dot_reset_and_rail_count_and_reset_takes_pin_out() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // At built-in defaults (nothing pinned), no General row has a dot or "Reset", and rail shows no pinned count.
    for descriptor in group_rows(SCHEMA, SettingGroup::General) {
        assert!(
            find(&rt, &row_dot_key(descriptor.key)).is_none(),
            "{} should not show dot when unpinned",
            descriptor.key
        );
        assert!(
            find(&rt, &row_reset_key(descriptor.key)).is_none(),
            "{} should not show Reset when unpinned",
            descriptor.key
        );
    }
    assert!(find(&rt, &nav_count_key(SettingGroup::General)).is_none());

    // A Setting pinned to its own built-in default value IS marked as pinned, resettable, and counted in the rail.
    let mut pinned_to_default = SettingsSnapshot::default();
    pinned_to_default.pinned.insert(
        "sidebar.rowDensity".to_owned(),
        std::path::PathBuf::from("settings.json"),
    );
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(pinned_to_default)),
    );
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_some());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_some());
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::General)), "1");

    // Pressing Reset on a Setting pinned to its own default sends its reset mutation and optimistically clears dot/count.
    scroll_list_to(&mut rt, &row_key("sidebar.rowDensity"));
    press(&mut rt, &row_reset_key("sidebar.rowDensity"));
    let default_resets = setting_mutations(&mut replies);
    assert_eq!(default_resets.len(), 1);
    assert_eq!(
        default_resets[0].1,
        SettingMutation::SidebarRowDensity { value: None }
    );
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_none());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_none());
    assert!(find(&rt, &nav_count_key(SettingGroup::General)).is_none());
    // Reconcile the cleared snapshot from the Server.
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: default_resets[0].0,
            snapshot: Box::new(SettingsSnapshot::default()),
        }),
    );

    // Change sidebar.rowDensity to Balanced via pointer press on segment 1.
    scroll_list_to(&mut rt, &row_key("sidebar.rowDensity"));
    press(&mut rt, &row_segment_key("sidebar.rowDensity", 1));
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    assert_eq!(
        mutations[0].1,
        SettingMutation::SidebarRowDensity {
            value: Some(SidebarRowDensity::Balanced),
        }
    );

    // Only sidebar.rowDensity shows dot and "Reset", and General's rail count is 1.
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_some());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_some());
    assert_eq!(text_of(&rt, &row_reset_key("sidebar.rowDensity")), "Reset");
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::General)), "1");
    assert!(find(&rt, &row_dot_key("updates.mode")).is_none());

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

    // Clicking a switch row (`composer.collapsePastes`, default true) toggles it off, marks it pinned,
    // and clicking its Reset takes the pin out.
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

// ---- Criterion 6: Tab order, updates.mode row 0 keyboard navigation, and every key on Mac and Windows ----

#[test]
fn tab_stops_and_every_key_on_mac_and_windows() {
    for platform in [Platform::Mac, Platform::Windows] {
        let (mut rt, mut replies) = attached_window(platform);
        let _ = asked(&mut replies);

        // Open via ⌘, / Ctrl+, -> lands on row 0 of General (`updates.mode`).
        send_char(&mut rt, ',', primary_mods(platform));
        assert!(rt.state.settings.is_open(), "{platform:?} opens on chord");
        assert_eq!(rt.state.settings.group, SettingGroup::General);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("updates.mode").as_str())
        );

        // Sheet DOM / Tab order on General: Close -> Category rail (1 stop) -> Check now -> Rows listbox (1 stop).
        let shift = Mods {
            shift: true,
            ..BARE
        };
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused(&rt).as_deref(), Some(SETTINGS_CLOSE_KEY));
        // Return on the close button does nothing.
        send_key(&mut rt, Key::Enter, BARE);
        assert!(
            rt.state.settings.is_open(),
            "Return on close button must do nothing"
        );
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(nav_key(SettingGroup::General).as_str())
        );
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(focused(&rt).as_deref(), Some("settings-update-check"));
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("updates.mode").as_str())
        );
        // Shift+Tab cycles back cleanly: Check now -> Category rail -> Close -> rows listbox.
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(focused(&rt).as_deref(), Some("settings-update-check"));
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(nav_key(SettingGroup::General).as_str())
        );
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(focused(&rt).as_deref(), Some(SETTINGS_CLOSE_KEY));
        send_key(&mut rt, Key::Tab, shift);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("updates.mode").as_str())
        );

        // Keyboard navigation directly on `updates.mode` (row 0): ← stops at Auto, → steps Auto -> Check only -> Off.
        send_key(&mut rt, Key::Left, BARE);
        assert!(setting_mutations(&mut replies).is_empty());
        send_key(&mut rt, Key::Right, BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::UpdatesMode {
                value: Some(shaman_protocol::UpdateMode::CheckOnly)
            }]
        );
        send_key(&mut rt, Key::Right, BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::UpdatesMode {
                value: Some(shaman_protocol::UpdateMode::Off)
            }]
        );
        send_key(&mut rt, Key::Right, BARE);
        assert!(
            setting_mutations(&mut replies).is_empty(),
            "→ must stop at last choice"
        );
        // Space wraps Off -> Auto.
        send_char(&mut rt, ' ', BARE);
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::UpdatesMode {
                value: Some(shaman_protocol::UpdateMode::Auto)
            }]
        );
        // ⌘D / Ctrl+D resets `updates.mode`.
        send_char(&mut rt, 'd', primary_mods(platform));
        assert_eq!(
            setting_mutations(&mut replies)
                .into_iter()
                .map(|(_, m)| m)
                .collect::<Vec<_>>(),
            vec![SettingMutation::UpdatesMode { value: None }]
        );

        // Return on a Fixed row does nothing.
        send_key(&mut rt, Key::Enter, BARE);
        assert!(setting_mutations(&mut replies).is_empty());
        assert!(rt.state.settings.is_open());

        // ↓ moves down from row 0 (updates.mode) to row 1 (derivation.errand); ↑ moves back up.
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("derivation.errand").as_str())
        );
        send_key(&mut rt, Key::Up, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("updates.mode").as_str())
        );

        // On macOS, ⌃N and ⌃P also move rows.
        if platform == Platform::Mac {
            send_char(&mut rt, 'n', Mods { ctrl: true, ..BARE });
            assert_eq!(
                focused(&rt).as_deref(),
                Some(row_key("derivation.errand").as_str())
            );
            send_char(&mut rt, 'p', Mods { ctrl: true, ..BARE });
            assert_eq!(
                focused(&rt).as_deref(),
                Some(row_key("updates.mode").as_str())
            );
        }

        // Move to a switch row whose choices are ordered ["true", "false"] (`composer.collapsePastes`, starts true/On).
        let collapse_idx = group_rows(SCHEMA, SettingGroup::General)
            .iter()
            .position(|d| d.key == "composer.collapsePastes")
            .expect("composer.collapsePastes is listed in General");
        for _ in 0..collapse_idx {
            send_key(&mut rt, Key::Down, BARE);
        }
        assert_eq!(
            focused(&rt).as_deref(),
            Some(row_key("composer.collapsePastes").as_str())
        );
        // Already On: → stops at On; ← turns Off; ← again stops at Off.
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

#[test]
fn wsl_from_general_returns_to_the_selected_control() {
    let (mut rt, _replies) = attached_window(Platform::Windows);
    rt.update(|window, tx| window.open_settings(tx));
    settled(&mut rt);
    let previous = focused(&rt).unwrap();
    assert!(find(&rt, WSL_KEY).is_none());
    rt.update(|window, tx| assert!(window.run_command(SemanticCommandId::WslOpen, tx)));
    settled(&mut rt);
    assert!(rt.state.model.wsl().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);
    assert_eq!(focused(&rt), Some(previous));

    // The WSL button exists here but was not the launcher.
    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    settled(&mut rt);
    let previous = focused(&rt).unwrap();
    assert_ne!(previous, WSL_KEY);
    rt.update(|window, tx| assert!(window.run_command(SemanticCommandId::WslOpen, tx)));
    settled(&mut rt);
    assert!(rt.state.model.wsl().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);
    assert_eq!(focused(&rt), Some(previous));
}

#[test]
fn switching_to_a_distribution_retires_the_settings_editor_and_opener() {
    let (mut rt, _replies) = attached_window(Platform::Windows);
    crate::testing::pose(&mut rt, "settings-remote-edit");
    rt.update(|window, tx| {
        window.platform = Platform::Windows;
        window.settings.access_opener = Some(AccessOpener::Sidebar);
        assert!(window.model.access_reading().editor.draft().is_some());
        assert!(window.open_wsl_dialog(tx));
    });
    settled(&mut rt);
    assert!(rt.state.model.wsl().is_open());
    rt.update(|window, tx| window.wsl_begin_there("studio".to_owned(), tx));
    settled(&mut rt);
    assert!(!rt.state.settings.is_open());
    assert!(!rt.state.model.wsl().is_open());
    assert!(rt.state.settings.access_opener.is_none());
    assert!(rt.state.settings.remote_name.text.is_empty());
    assert!(rt.state.model.access_reading().editor.draft().is_none());
}

#[test]
fn remote_access_keeps_the_remote_session_and_selected_draft() {
    for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
        for configured in [false, true] {
            check_remote_draft_return(platform, configured);
        }
    }
}

fn check_remote_draft_return(platform: Platform, configured: bool) {
    let (mut rt, mut replies) = attached_window(platform);
    crate::testing::pose(&mut rt, "band-remote");
    rt.update(move |w, _| {
        w.platform = platform;
        if configured {
            let _ = w.model.apply(fixtures::settings_snapshot_event(|snapshot| {
                snapshot.settings.server.description = "Desk".into();
                snapshot.settings.serving.port = 8443;
                snapshot
                    .pinned
                    .insert("server.description".into(), "shaman.jsonc".into());
            }));
        }
    });
    rt.set_viewport((520.0, 700.0), 2.0);
    settled(&mut rt);
    let route = rt.state.model.open().route().unwrap().clone();
    send_text(&mut rt, "unsent draft");
    rt.update(|w, _| w.composer.set_selection(7, 12));
    rt.frame(0.0);
    assert_eq!(rt.state.composer.selected(), "draft");
    let _ = asked(&mut replies);
    if configured {
        send_char(
            &mut rt,
            'p',
            Mods {
                shift: true,
                ..primary_mods(platform)
            },
        );
        send_text(&mut rt, "settings");
        press(
            &mut rt,
            &crate::palette::palette_row_key(SemanticCommandId::SettingsOpen),
        );
    } else {
        send_char(&mut rt, ',', primary_mods(platform));
    }
    let previous = Mods {
        ctrl: true,
        shift: true,
        ..BARE
    };
    send_key(&mut rt, Key::Tab, previous);
    send_key(&mut rt, Key::Tab, previous);
    assert_eq!(focused(&rt), Some(row_key("serving.enabled")));
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::RemoteAccess)),
        if configured {
            "Remote access · This machine · Desk"
        } else {
            "Remote access · This machine"
        }
    );
    assert!(rect(&rt, SETTINGS_SHEET_KEY).w < 560.0);
    assert!(
        rect(&rt, &row_control_key("serving.enabled")).y
            >= rect(&rt, &row_description_key("serving.enabled")).bottom()
    );
    assert_eq!(
        find(&rt, &row_reset_key("server.description")).is_some(),
        configured
    );
    assert!(matches!(
        asked(&mut replies).as_slice(),
        [Ask::Own(
            crate::run::OwnRequest::ReadPassiveServingDiagnostics { .. }
        )]
    ));
    send_key(&mut rt, Key::Escape, BARE);
    assert_eq!(rt.state.model.open().route(), Some(&route));
    assert!(rt.state.composer.focused);
    assert_eq!(
        rt.state
            .model
            .drafts()
            .text(&rt.state.model.draft_in_view()),
        "unsent draft"
    );
    assert_eq!(rt.state.composer.selected(), "draft", "{platform:?}");
    send_text(&mut rt, "replacement");
    assert_eq!(
        rt.state
            .model
            .drafts()
            .text(&rt.state.model.draft_in_view()),
        "unsent replacement"
    );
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
        shaman_protocol::Origin::Local,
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
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.sidebar.row_density = SidebarRowDensity::Balanced;
    snapshot.settings.composer.collapse_pastes = false;
    snapshot.pinned.insert(
        "sidebar.rowDensity".to_owned(),
        std::path::PathBuf::from("settings.toml"),
    );
    snapshot.pinned.insert(
        "composer.collapsePastes".to_owned(),
        std::path::PathBuf::from("settings.toml"),
    );
    // Also pin `updates.mode` to its own built-in default to verify ", pinned" is driven by pinned map.
    snapshot.pinned.insert(
        "updates.mode".to_owned(),
        std::path::PathBuf::from("settings.toml"),
    );
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snapshot)));
    // Every choice is on offer once a Remote is paired.
    let studio = fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available);
    land(&mut rt, server(ManagedEvent::Remotes(vec![studio])));
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let effective = rt.state.model.settings().clone();

    for &group in &PANEL_GROUPS {
        if group == SettingGroup::Providers {
            continue;
        }
        press(&mut rt, &nav_key(group));
        let tree = rt.accessibility_json();
        for (row_idx, descriptor) in group_rows(SCHEMA, group).into_iter().enumerate() {
            let control = row_control(descriptor).expect("listed setting has desktop control");
            let key = row_key(descriptor.key);
            let node =
                a11y_node(&tree, &key).unwrap_or_else(|| panic!("missing a11y node for row {key}"));

            // Role matches kind of value.
            let expected_role = match control {
                RowControl::Switch { .. } => "switch",
                RowControl::Segments { .. }
                | RowControl::PureNumeric { .. }
                | RowControl::HybridNumeric { .. }
                | RowControl::TextList { .. }
                | RowControl::Text { .. }
                | RowControl::AgentSelection { .. }
                | RowControl::OpenNamed { .. } => "list-box-option",
            };
            assert_eq!(node["role"], expected_role, "role for {}", descriptor.key);

            // Name is the Setting's label.
            assert_eq!(
                node["name"], descriptor.label,
                "name for {}",
                descriptor.key
            );

            // Value matches schema words / formatted numeric value / TextList or AgentSelection summary.
            let current_idx = effective_choice_index(descriptor, &effective);
            let expected_value = match control {
                RowControl::Switch { on_index, .. } => {
                    if current_idx == Some(on_index) {
                        "On".to_owned()
                    } else {
                        "Off".to_owned()
                    }
                }
                RowControl::Segments { choices } => current_idx
                    .and_then(|idx| {
                        choices.get(idx).map(|c| {
                            format!("{}, {} of {}", choice_words(c), idx + 1, choices.len())
                        })
                    })
                    .unwrap_or_default(),
                RowControl::PureNumeric { numeric } => {
                    let seed = numeric.seed(&effective);
                    numeric
                        .parse(&seed)
                        .map(|n| numeric.spell(n))
                        .unwrap_or(seed)
                }
                RowControl::HybridNumeric { named, numeric } => {
                    if let Some(idx) = current_idx {
                        choice_words(&named[idx])
                    } else {
                        let seed = numeric.seed(&effective);
                        numeric
                            .parse(&seed)
                            .map(|n| numeric.spell(n))
                            .unwrap_or(seed)
                    }
                }
                RowControl::TextList { choice } => {
                    text_list_accessible_value(choice, choice.seed(&effective).len())
                }
                RowControl::Text { choice } => {
                    text_setting::text_accessible_value(choice, &choice.seed(&effective))
                }
                RowControl::AgentSelection { named, choice } => {
                    if let Some(selection) = (choice.current)(&effective) {
                        format_pinned_agent_selection(rt.state.model.model_picker(), &selection).0
                    } else {
                        current_idx
                            .and_then(|idx| named.get(idx))
                            .map(choice_words)
                            .unwrap_or_default()
                    }
                }
                RowControl::OpenNamed { named, spell } => {
                    if let Some(idx) = current_idx {
                        format!(
                            "{}, {} of {}",
                            choice_words(&named[idx]),
                            idx + 1,
                            named.len()
                        )
                    } else {
                        format!("{}, from config", spell(&effective))
                    }
                }
            };
            assert_eq!(
                node["value"], expected_value,
                "value for {}",
                descriptor.key
            );

            // Description is the Setting's own, plus ", pinned" where pinned in ClientModel.
            let pinned = rt.state.model.is_pinned(descriptor.key);
            let desc = node["description"].as_str().unwrap_or("");
            assert!(
                desc.contains(descriptor.description),
                "description for {} should contain setting description: {desc:?}",
                descriptor.key
            );
            assert_eq!(
                desc.contains(", pinned"),
                pinned,
                "pinned description mismatch for {}: {desc:?}",
                descriptor.key
            );

            // Increment and decrement actions are exposed for rows supporting ← and → (not pure Numeric or TextList).
            let actions = a11y_actions(node);
            if matches!(
                control,
                RowControl::PureNumeric { .. }
                    | RowControl::TextList { .. }
                    | RowControl::Text { .. }
            ) {
                assert!(
                    !actions.contains(&"increment") && !actions.contains(&"decrement"),
                    "row {} should not expose increment/decrement, got {actions:?}",
                    descriptor.key
                );
            } else {
                assert!(
                    actions.contains(&"increment") && actions.contains(&"decrement"),
                    "row {} should expose increment & decrement, got {actions:?}",
                    descriptor.key
                );
            }

            // Fixed, OpenNamed, and unselected Open rows keep inner controls hidden from the accessibility tree.
            let is_selected = row_idx == rt.state.settings.selected_row(group);
            let exposes_inner = is_selected
                && (matches!(
                    control,
                    RowControl::TextList { .. } | RowControl::Text { .. }
                ) || matches!(
                    control,
                    RowControl::AgentSelection { choice, .. }
                        if (choice.current)(&effective).is_some()
                ) || rt
                    .state
                    .settings
                    .row_has_active_numeric_input(descriptor, &effective)
                    .is_some());
            if !exposes_inner {
                assert!(
                    node.get("children").is_none(),
                    "row {} must be one leaf item with hidden inner controls, got {:?}",
                    descriptor.key,
                    node.get("children")
                );
            }
        }
    }

    // Return to General for specific value & Increment/Decrement checks.
    press(&mut rt, &nav_key(SettingGroup::General));
    let tree = rt.accessibility_json();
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
        handed(RuntimeEvent::GraceElapsed(shaman_protocol::Origin::Local)),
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

    // Switch to Appearance and change `appearance.mode` to Dark -> applies at once once the Server answers.
    press(&mut rt, &nav_key(SettingGroup::Appearance));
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
        shaman_protocol::Origin::Local,
        fixtures::session().id,
    );
    rt.update(move |window, _| window.notification_clicked(target));
    rt.frame(0.0);
    assert!(!rt.state.settings.is_open());
}

#[test]
fn changing_fold_settings_from_sheet_refolds_open_transcript_behind_sheet_and_parked_views() {
    use shaman_client_model::transcript::{FoldStep, UnitKey};
    use shaman_protocol::{FoldPosture, GroupPosture, Origin, SessionId, SessionReference};

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Refold");
    let (working, [built, _]) = fixtures::still_working(&mut snapshot);
    let open_ref = SessionReference::new(Origin::Local, session.id);
    let parked_ref = SessionReference::new(Origin::Remote("studio".to_owned()), SessionId::new());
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
            window.toggle_turn(working);
            // The live marker opens its groups. Close this one so the change
            // to the group setting below has a visible effect.
            window.press_group(built, false);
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

    // Open the settings sheet, switch to the target group, and arrow to the row.
    let select_row = |rt: &mut Runtime<Window>, group: SettingGroup, target_key: &str| {
        press(rt, &nav_key(group));
        let rows = group_rows(SCHEMA, group);
        let target = rows
            .iter()
            .position(|descriptor| descriptor.key == target_key)
            .expect("setting listed in desktop settings view");
        while rt.state.settings.selected_row(group) < target {
            send_key(rt, Key::Down, BARE);
        }
        while rt.state.settings.selected_row(group) > target {
            send_key(rt, Key::Up, BARE);
        }
        settled(rt);
    };

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    select_row(&mut rt, SettingGroup::Transcript, "transcript.groups");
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
    select_row(
        &mut rt,
        SettingGroup::Transcript,
        "transcript.defaultFoldPosture",
    );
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
    select_row(&mut rt, SettingGroup::Appearance, "appearance.mode");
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

#[test]
fn monotonic_responsive_breakpoints_across_960_820_700_600_and_520_widths_and_rail_hidden_in_providers_subviews()
 {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    // Viewport widths that produce exact sheet widths after 2 * SHEET_MARGIN (48 pt):
    // 960 (capped to 920), 820, 700, 600, 520.
    let cases = [
        (1008.0_f32, 920.0_f32, true, false), // Wide: rail + side-by-side + two-column
        (868.0_f32, 820.0_f32, true, false),  // Wide: rail + side-by-side + two-column
        (748.0_f32, 700.0_f32, false, false), // Medium: 44pt pill strip + side-by-side + two-column
        (648.0_f32, 600.0_f32, false, false), // Medium: 44pt pill strip + side-by-side + two-column
        (568.0_f32, 520.0_f32, false, true),  // Compact: 44pt pill strip + stacked + stacked
    ];

    for (viewport_w, expected_sheet_w, expect_rail, expect_stacked) in cases {
        rt.set_viewport((viewport_w, 800.0), 2.0);
        rt.frame(0.0);
        rt.frame(0.0);

        let sheet = rect(&rt, SETTINGS_SHEET_KEY);
        assert!(
            (sheet.w - expected_sheet_w).abs() < 0.5,
            "viewport {viewport_w}: expected sheet width {expected_sheet_w}, got {}",
            sheet.w
        );

        let rail = rect(&rt, SETTINGS_RAIL_KEY);
        let tree = rt.accessibility_json();
        let rail_a11y = a11y_node(&tree, SETTINGS_RAIL_KEY).expect("rail a11y node");
        assert_eq!(rail_a11y["role"], "tab-list");
        if expect_rail {
            assert_eq!(
                rail.w, RAIL_WIDTH,
                "wide sheet {expected_sheet_w} uses 196pt rail"
            );
            assert_eq!(rail_a11y["orientation"], "vertical");
        } else {
            assert_eq!(
                rail.h, PILL_STRIP_HEIGHT,
                "medium/compact sheet {expected_sheet_w} uses fixed 44pt pill strip"
            );
            assert_eq!(rail_a11y["orientation"], "horizontal");
        }

        let label = rect(&rt, &row_label_key("updates.mode"));
        let desc = rect(&rt, &row_description_key("updates.mode"));
        let control = rect(&rt, &row_control_key("updates.mode"));
        if expect_stacked {
            assert!(
                control.y >= desc.bottom() - 0.5,
                "sheet {expected_sheet_w} stacks Setting controls beneath description"
            );
        } else {
            assert!(
                control.x > label.right(),
                "sheet {expected_sheet_w} keeps Setting controls side-by-side"
            );
        }

        // Switch to Providers and verify matching monotonic two-column (244pt list) vs stacked transition.
        press(&mut rt, &nav_key(SettingGroup::Providers));
        settled(&mut rt);
        let _ = asked(&mut replies);
        let list_pane = rect(&rt, providers::LIST_PANE_KEY);
        let detail = rect(&rt, providers::DETAIL_KEY);
        if expect_stacked {
            assert!(
                detail.y >= list_pane.bottom() - 0.5,
                "sheet {expected_sheet_w} stacks Providers detail beneath list"
            );
        } else {
            assert_eq!(
                list_pane.w,
                split::LIST_PANE_WIDTH,
                "sheet {expected_sheet_w} uses 244pt Providers list pane"
            );
            assert!(
                detail.x >= list_pane.right() - 0.5,
                "sheet {expected_sheet_w} lays Providers detail beside list"
            );
        }

        // Return to General for next width check.
        press(&mut rt, &nav_key(SettingGroup::General));
        settled(&mut rt);
    }

    // Rail and pill strip hide while Providers subviews (Registry / ManualForm) are open.
    rt.set_viewport((1280.0, 800.0), 2.0);
    rt.frame(0.0);
    rt.frame(0.0);
    press(&mut rt, &nav_key(SettingGroup::Providers));
    settled(&mut rt);
    assert!(find(&rt, SETTINGS_RAIL_KEY).is_some());

    rt.update(|window, _| {
        window.settings.providers.subview = providers::ProvidersSubview::Registry;
    });
    rt.frame(0.0);
    assert!(
        find(&rt, SETTINGS_RAIL_KEY).is_none(),
        "vertical rail hides during Registry subview"
    );

    rt.set_viewport((700.0, 800.0), 2.0);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        find(&rt, SETTINGS_RAIL_KEY).is_none(),
        "horizontal pill strip hides during Registry subview"
    );

    rt.update(|window, _| {
        window.settings.providers.pose_manual_form(None);
    });
    rt.frame(0.0);
    assert!(
        find(&rt, SETTINGS_RAIL_KEY).is_none(),
        "pill strip hides during ManualForm subview"
    );
}

#[test]
fn category_rail_supports_selection_follows_focus_arrows_home_end_enter_ctrl_tab_and_row_memory() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Move to row 2 of General (`sidebar.initialVisibility`) so we can verify per-group row memory.
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("sidebar.initialVisibility").as_str())
    );
    assert_eq!(rt.state.settings.selected_row(SettingGroup::General), 2);

    // Focus the category rail and step via arrows with selection-follows-focus.
    rt.update(|_, tx| tx.focus(nav_key(SettingGroup::General), true));
    rt.frame(0.0);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(nav_key(SettingGroup::General).as_str())
    );

    // ↓ steps General -> Providers while keeping focus on the rail item.
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::Providers);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(nav_key(SettingGroup::Providers).as_str())
    );
    let _ = asked(&mut replies);

    // → also steps in vertical rail (Providers -> Integrations -> Appearance).
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::Integrations);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(nav_key(SettingGroup::Integrations).as_str())
    );
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::Appearance);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(nav_key(SettingGroup::Appearance).as_str())
    );

    // End clamps to Experimental; ↓ wraps Experimental -> General; ↑ wraps General -> Experimental.
    send_key(&mut rt, Key::End, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::Experimental);
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::General);
    send_key(&mut rt, Key::Up, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::Experimental);
    // Home clamps to General.
    send_key(&mut rt, Key::Home, BARE);
    assert_eq!(rt.state.settings.group, SettingGroup::General);

    // Enter on the rail steps into General's remembered row (row 2 = `sidebar.initialVisibility`).
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("sidebar.initialVisibility").as_str())
    );

    // Ctrl+Tab cycles across PANEL_GROUPS and focuses each group's remembered row.
    let ctrl = Mods { ctrl: true, ..BARE };
    let ctrl_shift = Mods {
        ctrl: true,
        shift: true,
        ..BARE
    };
    send_key(&mut rt, Key::Tab, ctrl); // General -> Providers
    assert_eq!(rt.state.settings.group, SettingGroup::Providers);
    send_key(&mut rt, Key::Tab, ctrl); // Providers -> Integrations
    assert_eq!(rt.state.settings.group, SettingGroup::Integrations);
    send_key(&mut rt, Key::Tab, ctrl); // Integrations -> Appearance
    assert_eq!(rt.state.settings.group, SettingGroup::Appearance);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("appearance.mode").as_str())
    );
    send_key(&mut rt, Key::Tab, ctrl); // Appearance -> Transcript
    assert_eq!(rt.state.settings.group, SettingGroup::Transcript);
    send_key(&mut rt, Key::Down, BARE); // Remember row 1 (`transcript.groups`) on Transcript
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("transcript.groups").as_str())
    );

    // Ctrl+Shift+Tab cycles backward: Transcript -> Appearance -> Integrations -> Providers -> General (restores row
    // 2!).
    send_key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(rt.state.settings.group, SettingGroup::Appearance);
    send_key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(rt.state.settings.group, SettingGroup::Integrations);
    send_key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(rt.state.settings.group, SettingGroup::Providers);
    send_key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(rt.state.settings.group, SettingGroup::General);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("sidebar.initialVisibility").as_str())
    );

    // Clicking Transcript restores its remembered row (`transcript.groups`).
    press(&mut rt, &nav_key(SettingGroup::Transcript));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("transcript.groups").as_str())
    );

    // Ctrl+Tab is suppressed inside Providers subviews and removal confirmation dialog.
    press(&mut rt, &nav_key(SettingGroup::Providers));
    rt.update(|window, _| {
        window.settings.providers.subview = providers::ProvidersSubview::Registry;
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::Tab, ctrl);
    assert_eq!(
        rt.state.settings.group,
        SettingGroup::Providers,
        "Ctrl+Tab must be suppressed in Registry subview"
    );
    rt.update(|window, _| {
        window.settings.providers.subview = providers::ProvidersSubview::Detail;
        window.settings.providers.removal = Some(providers::RemovalDialog {
            provider: shaman_protocol::ProviderId::new("goose"),
            name: "Goose".to_owned(),
            removal: shaman_client_model::provider_management::Removal {
                kind: shaman_client_model::provider_management::RemovalKind::Remove,
                reverts_to: None,
            },
            removing: None,
            failure: None,
        });
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::Tab, ctrl_shift);
    assert_eq!(
        rt.state.settings.group,
        SettingGroup::Providers,
        "Ctrl+Shift+Tab must be suppressed while removal confirmation is open"
    );
    rt.update(|window, _| window.settings.providers.removal = None);
    rt.frame(0.0);

    // Closing and reopening resets group to General and row memory to row 0 (`updates.mode`).
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.settings.is_open());
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    assert_eq!(rt.state.settings.group, SettingGroup::General);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("updates.mode").as_str())
    );
    assert_eq!(rt.state.settings.selected_row(SettingGroup::General), 0);
    assert_eq!(rt.state.settings.selected_row(SettingGroup::Transcript), 0);
}

#[test]
fn pickers_stack_above_settings_in_overlay_layer_and_settings_chord_respects_open_picker() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    assert!(rt.state.settings.is_open());

    // Open a picker while Settings remains open (as Setting-mode ModelPicker / DirectoryBrowser do).
    rt.update(|window, _| {
        let _ = window.model.directory_browser_mut().open(
            shaman_protocol::Origin::Local,
            crate::fixtures::workspace(),
            shaman_client_model::directory_browser::DirectoryBrowserProvenance::FromListEditor,
        );
    });
    rt.frame(0.0);
    assert!(rt.state.settings.is_open());
    assert!(rt.state.has_picker_open());

    // Verify picker dialog renders AFTER settings-layer in DOM order (stacking visually above Settings).
    let keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.key)
        .collect();
    let settings_pos = keys
        .iter()
        .position(|k| k == SETTINGS_LAYER_KEY)
        .expect("settings-layer rendered");
    let picker_pos = keys
        .iter()
        .position(|k| k == "directory-browser-footer")
        .expect("directory browser dialog rendered");
    assert!(
        picker_pos > settings_pos,
        "picker ({picker_pos}) must stack above settings-layer ({settings_pos})"
    );

    // ⌘, while a picker is stacked over Settings must not close Settings out from beneath the picker.
    send_char(&mut rt, ',', primary_mods(Platform::Mac));
    assert!(
        rt.state.settings.is_open(),
        "Settings must remain open beneath an open picker"
    );
}

#[test]
fn debug_scenes_settings_medium_narrow_and_update_card_render_cleanly() {
    use crate::testing::pose;

    let mut rt = Opening::new().open().rt;

    // `settings`: wide rail + side-by-side rows + 2 pinned General rows counted in rail.
    pose(&mut rt, "settings");
    assert_eq!(rect(&rt, SETTINGS_SHEET_KEY).w, SHEET_MAX_WIDTH);
    assert_eq!(rect(&rt, SETTINGS_RAIL_KEY).w, RAIL_WIDTH);
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::General)), "2");
    assert!(find(&rt, &row_dot_key("sidebar.rowDensity")).is_some());
    assert!(find(&rt, &row_reset_key("sidebar.rowDensity")).is_some());
    assert!(find(&rt, SETTINGS_FOOT_KEY).is_none());

    // `settings-medium`: ~660pt sheet + fixed 44pt pill strip + side-by-side rows.
    pose(&mut rt, "settings-medium");
    assert_eq!(rect(&rt, SETTINGS_SHEET_KEY).w, 660.0);
    assert_eq!(rect(&rt, SETTINGS_RAIL_KEY).h, PILL_STRIP_HEIGHT);
    assert!(
        rect(&rt, &row_control_key("updates.mode")).x
            > rect(&rt, &row_label_key("updates.mode")).right()
    );

    // `settings-narrow`: < 560pt sheet + fixed 44pt pill strip + stacked rows.
    pose(&mut rt, "settings-narrow");
    assert_eq!(rect(&rt, SETTINGS_SHEET_KEY).w, 520.0);
    assert_eq!(rect(&rt, SETTINGS_RAIL_KEY).h, PILL_STRIP_HEIGHT);
    assert!(
        rect(&rt, &row_control_key("updates.mode")).y
            >= rect(&rt, &row_description_key("updates.mode")).bottom() - 0.5
    );

    // `settings-update-card`: unified card with Review button and `updates.mode` as row 0.
    pose(&mut rt, "settings-update-card");
    assert!(find(&rt, crate::update::card::CARD_KEY).is_some());
    assert!(find(&rt, "settings-update-review").is_some());
    assert!(find(&rt, &row_key("updates.mode")).is_some());

    // `settings-diagnostics`: whole-file error banner, both per-key diagnostic tones, rail dots, and expanded disclosure.
    pose(&mut rt, "settings-diagnostics");
    assert!(find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some());
    assert!(find(&rt, &file_error_key(0)).is_some());
    assert!(find(&rt, &row_diagnostic_key("updates.mode", 0)).is_some());
    assert!(find(&rt, &row_diagnostic_key("sidebar.initialVisibility", 0)).is_some());
    assert!(find(&rt, &nav_dot_key(SettingGroup::General)).is_some());
    assert!(find(&rt, &nav_dot_key(SettingGroup::Appearance)).is_some());
    assert!(find(&rt, &row_disclosure_key("sidebar.initialVisibility")).is_some());
    assert!(find(&rt, &row_copy_key("sidebar.initialVisibility")).is_some());
}

fn a11y_announcer(tree: &Value) -> &Value {
    tree.get("children")
        .and_then(Value::as_array)
        .and_then(|children| {
            children.iter().find(|child| {
                child.get("role").and_then(Value::as_str) == Some("status")
                    && child.get("key").is_none()
            })
        })
        .expect("root accessibility tree always carries Rune's announcer status node")
}

/// The announcer's spoken words, stripping Rune's repeat-busting trailing zero-width space.
fn announced_words(tree: &Value) -> Option<String> {
    a11y_announcer(tree)
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim_end_matches('\u{200B}').to_owned())
}

/// Platform-rooted home directory fixture shared by path-formatting tests.
fn test_home_dir() -> std::path::PathBuf {
    if cfg!(windows) {
        std::path::PathBuf::from(r"C:\Users\alice")
    } else {
        std::path::PathBuf::from("/home/alice")
    }
}

/// Platform-rooted Config Document path fixture so tests pass on macOS, Linux, and Windows alike.
fn test_config_file(name: &str) -> std::path::PathBuf {
    test_home_dir().join(".config").join("shaman").join(name)
}

/// Builds a whole-file Config Document `Error` diagnostic for `file`.
fn whole_file_error_diagnostic(
    file: &std::path::Path,
    message: impl Into<String>,
) -> shaman_protocol::SettingsDiagnostic {
    shaman_protocol::SettingsDiagnostic {
        severity: shaman_protocol::SettingsDiagnosticSeverity::Error,
        file: file.to_path_buf(),
        key: None,
        message: message.into(),
    }
}

/// Builds a `SettingsSnapshot` holding the provided diagnostics.
fn snapshot_with_diagnostics(
    diagnostics: Vec<shaman_protocol::SettingsDiagnostic>,
) -> SettingsSnapshot {
    SettingsSnapshot {
        diagnostics,
        ..Default::default()
    }
}

#[test]
fn whole_file_error_banner_stays_above_every_group_and_preserves_tab_order() {
    use shaman_protocol::{SettingsDiagnostic, SettingsDiagnosticSeverity};

    let (mut rt, _replies) = attached_window(Platform::Mac);
    let config_file = test_config_file("shaman.jsonc");
    let second_file = test_config_file("providers.jsonc");
    let fallback_file = test_config_file("shaman.json");
    let expected_label = local_workspace_paths(&rt.state).label(&config_file);
    let second_label = local_workspace_paths(&rt.state).label(&second_file);

    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(snapshot_with_diagnostics(
            vec![
                whole_file_error_diagnostic(
                    &config_file,
                    "ignored because it is not valid JSONC: expected value",
                ),
                whole_file_error_diagnostic(
                    &second_file,
                    "ignored because it is not valid JSONC: unexpected comma",
                ),
                // A shadowed-file Warning (key: None, Warning) must not show inside the whole-file error banner.
                SettingsDiagnostic {
                    severity: SettingsDiagnosticSeverity::Warning,
                    file: fallback_file,
                    key: None,
                    message: "ignored because shaman.jsonc exists and wins".to_owned(),
                },
            ],
        ))),
    );

    rt.update(|window, tx| window.open_settings(tx));
    settled(&mut rt);

    // Visible above General's scroll body with formatted messages and without shadowed warnings.
    assert!(find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some());
    assert_eq!(
        text_of(&rt, &file_error_key(0)),
        format!("{expected_label}: ignored because it is not valid JSONC: expected value")
    );
    assert_eq!(
        text_of(&rt, &file_error_key(1)),
        format!("{second_label}: ignored because it is not valid JSONC: unexpected comma")
    );
    assert!(find(&rt, &file_error_key(2)).is_none());
    let banner_before_scroll = rect(&rt, SETTINGS_FILE_ERRORS_KEY);
    assert!(
        rect(&rt, SETTINGS_LIST_KEY).y >= banner_before_scroll.bottom(),
        "whole-file error banner stands above the group scroll body (#1015 §4.1)"
    );

    // Scrolling down to the last row in General never scrolls the banner out of view.
    let last_general_key = group_rows(SCHEMA, SettingGroup::General)
        .last()
        .expect("General has rows")
        .key;
    scroll_list_to(&mut rt, &row_key(last_general_key));
    assert!(
        (rect(&rt, SETTINGS_FILE_ERRORS_KEY).y - banner_before_scroll.y).abs() < 0.5,
        "banner stays pinned above the scroll body while scrolling rows"
    );

    // When the banner fits without overflow, it inserts no extra Tab stop between Category rail and Check now.
    let shift = Mods {
        shift: true,
        ..BARE
    };
    send_key(&mut rt, Key::Tab, shift);
    assert_eq!(focused(&rt).as_deref(), Some("settings-update-check"));
    send_key(&mut rt, Key::Tab, shift);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(nav_key(SettingGroup::General).as_str()),
        "Shift+Tab from Check now must land directly on Category rail when the banner fits"
    );

    // Visible across every group (Appearance, Providers including Registry & ManualForm subviews, Orchestration).
    for group in [
        SettingGroup::Appearance,
        SettingGroup::Providers,
        SettingGroup::Orchestration,
    ] {
        rt.update(move |window, tx| window.show_settings_group(group, false, tx));
        settled(&mut rt);
        assert!(
            find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some(),
            "whole-file error banner must remain visible on {group:?}"
        );
        if group == SettingGroup::Providers {
            let sheet = rect(&rt, SETTINGS_SHEET_KEY);
            let foot = rect(&rt, SETTINGS_FOOT_KEY);
            assert!(
                foot.bottom() <= sheet.bottom() + 1.0,
                "Providers footer ({}) must remain inside settings sheet ({}) with error banner shown",
                foot.bottom(),
                sheet.bottom()
            );
            rt.update(|window, _| {
                window.settings.providers.subview = providers::ProvidersSubview::Registry;
            });
            rt.frame(0.0);
            assert!(
                find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some(),
                "whole-file error banner must remain visible in Providers Registry subview"
            );
            rt.update(|window, _| {
                window.settings.providers.subview =
                    providers::ProvidersSubview::ManualForm { editing: None };
            });
            rt.frame(0.0);
            assert!(
                find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some(),
                "whole-file error banner must remain visible in Providers ManualForm subview"
            );
            rt.update(|window, _| {
                window.settings.providers.subview = providers::ProvidersSubview::Detail;
            });
            rt.frame(0.0);
        }
    }

    // Clean snapshot removes the banner.
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
    );
    rt.frame(0.0);
    assert!(find(&rt, SETTINGS_FILE_ERRORS_KEY).is_none());
}

#[test]
fn whole_file_error_banner_announcements_handle_open_live_arrival_partial_repair_and_reconnect() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    let config_file = test_config_file("shaman.jsonc");
    let second_file = test_config_file("providers.jsonc");

    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(snapshot_with_diagnostics(
            vec![
                whole_file_error_diagnostic(
                    &config_file,
                    "ignored because it is not valid JSONC: expected value",
                ),
                whole_file_error_diagnostic(
                    &second_file,
                    "ignored because it is not valid JSONC: unexpected comma",
                ),
            ],
        ))),
    );

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    // Visible alert banner carries `role("alert")` and `LiveRegion::Off` so announcements never duplicate or refire
    // on repair/reconnect; pre-existing errors announce once politely through Rune's announcer.
    let tree = rt.accessibility_json();
    let banner = a11y_node(&tree, SETTINGS_FILE_ERRORS_KEY).expect("alert banner in a11y tree");
    assert_eq!(banner["role"], "alert");
    assert!(
        banner["description"]
            .as_str()
            .is_some_and(|d| d.contains("not valid JSONC: expected value")),
        "alert banner description must carry diagnostic details: {:?}",
        banner["description"]
    );
    assert!(
        !a11y_states(banner).contains(&"live-polite")
            && !a11y_states(banner).contains(&"live-assertive"),
        "visible alert banner must not double-announce via its own live region: {:?}",
        a11y_states(banner)
    );
    let open_spoken = announced_words(&tree).unwrap_or_default();
    assert!(
        open_spoken.contains("not valid JSONC: expected value"),
        "opening Settings with an existing whole-file error announces its details politely: {open_spoken:?}"
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Fixing one of two pre-existing errors updates the banner without triggering a new announcement.
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(snapshot_with_diagnostics(
            vec![whole_file_error_diagnostic(
                &config_file,
                "ignored because it is not valid JSONC: expected value",
            )],
        ))),
    );
    rt.frame(0.0);
    assert!(find(&rt, &file_error_key(0)).is_some());
    assert!(find(&rt, &file_error_key(1)).is_none());
    let tree = rt.accessibility_json();
    assert_eq!(
        announced_words(&tree).as_deref(),
        Some(open_spoken.as_str()),
        "fixing one error must not trigger any new announcement"
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Live arrival of a new whole-file error alongside pre-existing error A announces ONLY the newly arrived error
    // assertively.
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(snapshot_with_diagnostics(
            vec![
                whole_file_error_diagnostic(
                    &config_file,
                    "ignored because it is not valid JSONC: expected value",
                ),
                whole_file_error_diagnostic(
                    &second_file,
                    "ignored because its top level is not an object",
                ),
            ],
        ))),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let live_spoken = announced_words(&tree).unwrap_or_default();
    assert!(
        live_spoken.contains("top level is not an object")
            && !live_spoken.contains("expected value"),
        "live arrival announces only the newly arrived error assertively: {live_spoken:?}"
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));

    // Repairing the live error while only the pre-existing error remains emits no announcement.
    let repaired_live = snapshot_with_diagnostics(vec![whole_file_error_diagnostic(
        &config_file,
        "ignored because it is not valid JSONC: expected value",
    )]);
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(repaired_live.clone())),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(
        announced_words(&tree).as_deref(),
        Some(live_spoken.as_str()),
        "repairing the live error must not re-announce the surviving pre-existing error"
    );

    // A reconnect that genuinely abbreviates the diagnostic's home path (`alice/...` -> `~/...`) while keeping the
    // exact same structured diagnostic updates visible text without triggering any announcement.
    let displayed_before_reconnect = text_of(&rt, &file_error_key(0));
    assert!(
        !displayed_before_reconnect.starts_with('~'),
        "initial path should be unabbreviated before home arrives: {displayed_before_reconnect}"
    );
    let reconnected_health = shaman_protocol::Health::new(
        shaman_protocol::ServerIdentity {
            instance_id: uuid::Uuid::nil(),
            pid: 2,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:test".to_owned(),
        },
        shaman_protocol::LifecycleState::Ready,
    )
    .with_onboarded(true)
    .with_workspace_paths(shaman_protocol::WorkspacePaths {
        home: Some(test_home_dir().to_string_lossy().into_owned()),
        ..Default::default()
    });
    land(&mut rt, server(ManagedEvent::Connected(reconnected_health)));
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(repaired_live)),
    );
    rt.frame(0.0);
    let displayed_after_reconnect = text_of(&rt, &file_error_key(0));
    assert_ne!(
        displayed_before_reconnect, displayed_after_reconnect,
        "reconnect with matching home directory must actually change displayed path abbreviation"
    );
    assert!(
        displayed_after_reconnect.starts_with('~'),
        "abbreviated label should start with ~: {displayed_after_reconnect}"
    );
    assert_eq!(
        announced_words(&rt.accessibility_json()).as_deref(),
        Some(live_spoken.as_str()),
        "path abbreviation change on reconnect must not trigger an assertive announcement"
    );
}

#[test]
fn whole_file_error_banner_overflow_stays_bounded_and_keyboard_scrollable_in_short_and_narrow_windows()
 {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    let config_file = test_config_file("shaman.jsonc");
    let many_errors: Vec<_> = (0..8)
        .map(|i| {
            whole_file_error_diagnostic(
                &config_file,
                format!(
                    "ignored error #{i}: unexpected token while parsing deeply nested configuration object"
                ),
            )
        })
        .collect();
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(snapshot_with_diagnostics(
            many_errors,
        ))),
    );
    rt.update(|window, tx| {
        window.viewport = [960.0, 360.0];
        window.open_settings(tx);
    });
    settled(&mut rt);

    // 1. Short wide General (960 × 360) with 8 errors keeps positive row list height and makes the overflowing
    // banner pane keyboard-focusable and scrollable via PageDown.
    assert!(
        rect(&rt, SETTINGS_LIST_KEY).h > 100.0,
        "General list must keep positive room beneath a tall error banner: {:?}",
        rect(&rt, SETTINGS_LIST_KEY)
    );
    let banner_box = rect(&rt, SETTINGS_FILE_ERRORS_SCROLL_KEY);
    assert!(
        rect(&rt, &file_error_key(7)).bottom() > banner_box.bottom() + 1.0,
        "8th error should overflow the capped banner viewport before scrolling"
    );
    let shift = Mods {
        shift: true,
        ..BARE
    };
    send_key(&mut rt, Key::Tab, shift);
    send_key(&mut rt, Key::Tab, shift);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(SETTINGS_FILE_ERRORS_SCROLL_KEY),
        "overflowing alert banner scroll pane must join keyboard Tab order"
    );
    let tree = rt.accessibility_json();
    let scroll_node = a11y_node(&tree, SETTINGS_FILE_ERRORS_SCROLL_KEY)
        .expect("alert banner scroll region in a11y tree");
    assert_eq!(scroll_node["role"], "region");
    assert_eq!(scroll_node["name"], FILE_ERROR_HEADING);
    for _ in 0..6 {
        send_key(&mut rt, Key::PageDown, BARE);
    }
    let last_after = rect(&rt, &file_error_key(7));
    assert!(
        last_after.bottom() <= banner_box.bottom() + 1.0 && last_after.y >= banner_box.y - 1.0,
        "keyboard PageDown on the focused alert scroll pane must bring overflowing error into view: {last_after:?} vs {banner_box:?}"
    );

    // 2. Short wide Providers (960 × 360) keeps a usable Providers list viewport (> 40 pt) beneath 8 errors.
    rt.update(|window, tx| window.show_settings_group(SettingGroup::Providers, false, tx));
    settled(&mut rt);
    assert!(
        rect(&rt, providers::LIST_KEY).h > 40.0,
        "Providers list viewport must keep positive room beneath a tall error banner in a short window: {:?}",
        rect(&rt, providers::LIST_KEY)
    );

    // 3. Very short narrow Providers (640 × 320, <= 330 pt high) keeps the banner visible even with a single long
    // wrapped diagnostic, and bases keyboard reachability on actual laid-out overflow (not error count).
    let long_single_error = whole_file_error_diagnostic(
        &config_file,
        "ignored because the deeply nested configuration object contains an unexpected trailing comma and malformed comment block across multiple lines of user settings that wraps far beyond the narrow banner viewport",
    );
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(snapshot_with_diagnostics(
            vec![long_single_error],
        ))),
    );
    rt.update(|window, _| {
        window.layout_width = 640.0;
        window.viewport = [640.0, 320.0];
    });
    settled(&mut rt);
    let narrow_banner_box = rect(&rt, SETTINGS_FILE_ERRORS_SCROLL_KEY);
    assert!(
        find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some() && narrow_banner_box.h >= 40.0,
        "Providers error banner must remain visible at 640 × 320: {narrow_banner_box:?}"
    );
    assert!(
        rect(&rt, &file_error_key(0)).bottom() > narrow_banner_box.bottom() + 1.0,
        "single long wrapped error must actually overflow the narrow 640 × 320 banner viewport"
    );
    let mut reached_narrow_banner = false;
    for _ in 0..24 {
        send_key(&mut rt, Key::Tab, BARE);
        if focused(&rt).as_deref() == Some(SETTINGS_FILE_ERRORS_SCROLL_KEY) {
            reached_narrow_banner = true;
            break;
        }
    }
    assert!(
        reached_narrow_banner,
        "single wrapped overflowing error must make the banner scroll pane keyboard-focusable"
    );
    for _ in 0..6 {
        send_key(&mut rt, Key::PageDown, BARE);
    }
    let wrapped_after = rect(&rt, &file_error_key(0));
    assert!(
        wrapped_after.bottom() <= narrow_banner_box.bottom() + 1.0,
        "keyboard PageDown must scroll the wrapped single error's tail into view: {wrapped_after:?} vs {narrow_banner_box:?}"
    );
}

#[test]
fn notification_permission_warning_follows_the_displayed_choice_and_window_focus() {
    use rune_notify::Permission;
    use shaman_protocol::settings::keys::NOTIFICATIONS_EVENTS as KEY;

    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let os = opened.recorded.notifications;
    let _replies = running(&mut rt);
    land(&mut rt, answered());
    land(&mut rt, settings(AppearanceMode::System));
    assert!(os.take_permission_check().is_none());
    rt.update(|window, tx| {
        window.platform = Platform::Mac;
        window.open_settings(tx);
    });
    settled(&mut rt);
    let warning = row_diagnostic_key(KEY, 0);
    assert!(find(&rt, &warning).is_none());
    os.take_permission_check().expect("All checks permission")(Permission::Denied);
    rt.frame(0.0);
    scroll_list_to(&mut rt, &row_key(KEY));
    let message = text_of(&rt, &warning);
    assert!(message.contains("System Settings") && message.contains("Allow Notifications"));
    let tree = rt.accessibility_json();
    assert!(
        a11y_node(&tree, &row_key(KEY)).unwrap()["description"]
            .as_str()
            .unwrap()
            .contains(&message)
    );
    let dot = nav_dot_key(SettingGroup::General);
    assert!(find(&rt, &dot).is_some());
    assert!(os.take_permission_check().is_none(), "no check per frame");

    // While the Server is still answering, the warning follows the selected segment.
    press(&mut rt, &row_segment_key(KEY, 2));
    assert!(find(&rt, &warning).is_none());
    assert!(find(&rt, &dot).is_none());
    assert!(os.take_permission_check().is_none());
    press(&mut rt, &row_segment_key(KEY, 1));
    os.take_permission_check()
        .expect("Attention checks permission")(Permission::Denied);
    rt.frame(0.0);
    assert!(find(&rt, &warning).is_some());

    // Returning from System Settings after granting permission clears the warning in place.
    rt.window_focus(false);
    rt.window_focus(true);
    rt.frame(0.0);
    os.take_permission_check().unwrap()(Permission::Allowed);
    rt.frame(0.0);
    assert!(find(&rt, &warning).is_none());
    assert!(find(&rt, &dot).is_none());
    assert!(os.events().is_empty());
}

#[test]
fn notification_permission_warning_fits_the_narrow_sheet_and_names_the_platform_settings() {
    use shaman_protocol::settings::keys::NOTIFICATIONS_EVENTS as KEY;

    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-notifications-blocked");
    rt.window_focus(true);
    for (platform, instruction) in [
        (Platform::Mac, "System Settings → Notifications → Shaman"),
        (Platform::Windows, "Settings → System → Notifications"),
        (
            Platform::Linux,
            "notification permissions in your system settings",
        ),
    ] {
        rt.update(|window, _| {
            window.platform = platform;
            window.settings.preview_width = Some(520.0);
        });
        settled(&mut rt);
        let warning = row_diagnostic_key(KEY, 0);
        assert!(text_of(&rt, &warning).contains(instruction));
        assert!(rect(&rt, &warning).y >= rect(&rt, &row_control_key(KEY)).bottom());
        assert!(rect(&rt, &warning).bottom() <= rect(&rt, SETTINGS_LIST_KEY).bottom());
    }
}

#[test]
fn notification_permission_skips_none_and_ignores_stale_or_inconclusive_replies() {
    use rune_notify::Permission;
    use shaman_protocol::{NotificationEvents, settings::keys::NOTIFICATIONS_EVENTS};

    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let os = opened.recorded.notifications;
    let _replies = running(&mut rt);
    land(&mut rt, answered());
    let events = |choice| settings_as(|s| s.notifications.events = choice);
    land(&mut rt, events(NotificationEvents::None));
    rt.update(|window, tx| window.open_settings(tx));
    settled(&mut rt);
    assert!(os.take_permission_check().is_none());

    let warning = row_diagnostic_key(NOTIFICATIONS_EVENTS, 0);
    land(&mut rt, events(NotificationEvents::All));
    let stale = os.take_permission_check().unwrap();
    land(&mut rt, events(NotificationEvents::None));
    land(&mut rt, events(NotificationEvents::Attention));
    os.take_permission_check().unwrap()(Permission::NotDetermined);
    stale(Permission::Denied);
    rt.frame(0.0);
    assert!(find(&rt, &warning).is_none());
    for status in [Permission::Provisional, Permission::Unavailable] {
        rt.update(|window, tx| window.close_settings(tx));
        rt.frame(0.0);
        rt.update(|window, tx| window.open_settings(tx));
        rt.frame(0.0);
        os.take_permission_check().unwrap()(status);
        rt.frame(0.0);
        assert!(find(&rt, &warning).is_none());
    }
}

#[test]
fn per_key_inline_diagnostics_show_distinct_tones_rail_dots_and_a11y_descriptions() {
    use crate::testing::pose;

    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-diagnostics");

    // Named scene poses the whole-file error banner and an expanded metadata disclosure alongside per-key strips.
    let list_r = rect(&rt, SETTINGS_LIST_KEY);
    assert!(find(&rt, SETTINGS_FILE_ERRORS_KEY).is_some());
    assert!(text_of(&rt, &file_error_key(0)).contains("not valid JSONC"));
    assert!(find(&rt, &row_disclosure_key("sidebar.initialVisibility")).is_some());
    assert!(find(&rt, &row_copy_key("sidebar.initialVisibility")).is_some());
    let disc_r = rect(&rt, &row_disclosure_key("sidebar.initialVisibility"));
    assert!(
        disc_r.y >= list_r.y - 0.5 && disc_r.bottom() <= list_r.bottom() + 0.5,
        "expanded disclosure {disc_r:?} must fit unclipped inside settings-list {list_r:?}"
    );

    // Inline strips render on both affected General rows (including `updates.mode`).
    let warn_key = row_diagnostic_key("updates.mode", 0);
    let next_key = row_diagnostic_key("sidebar.initialVisibility", 0);
    let warn_el = element(&rt, &warn_key);
    let next_el = element(&rt, &next_key);
    let warn_text = text_of(&rt, &warn_key);
    let next_text = text_of(&rt, &next_key);
    assert!(
        warn_text.starts_with("~") && warn_text.contains("ignored because its value is not one of"),
        "expected home-shortened formatted warning diagnostic: {warn_text}"
    );
    assert!(
        next_text.starts_with("~")
            && next_text.contains("changed outside Shaman; takes effect at the next start"),
        "expected home-shortened formatted AtNextStart diagnostic: {next_text}"
    );
    assert_ne!(
        warn_el.fill, next_el.fill,
        "Warning and AtNextStart inline strips must use distinct visual tones"
    );

    // Category rail shows diagnostic dots for General (Warning beats AtNextStart) and Appearance (AtNextStart),
    // and none for Transcript.
    let general_dot = element(&rt, &nav_dot_key(SettingGroup::General));
    let appearance_dot = element(&rt, &nav_dot_key(SettingGroup::Appearance));
    assert_ne!(
        general_dot.fill, appearance_dot.fill,
        "General (Warning) and Appearance (AtNextStart) rail dots must use distinct tones"
    );
    assert!(find(&rt, &nav_dot_key(SettingGroup::Transcript)).is_none());

    // Narrow pill strip (< 760pt) also renders the diagnostic dots.
    rt.update(|window, _| window.settings.preview_width = Some(660.0));
    rt.frame(0.0);
    assert!(find(&rt, &nav_dot_key(SettingGroup::General)).is_some());
    assert!(find(&rt, &nav_dot_key(SettingGroup::Appearance)).is_some());

    // Row accessible descriptions include active per-key diagnostic text.
    let tree = rt.accessibility_json();
    let updates_row = a11y_node(&tree, &row_key("updates.mode")).expect("updates.mode row");
    assert!(
        updates_row["description"]
            .as_str()
            .is_some_and(|d| d.contains("ignored because its value is not one of")),
        "updates.mode a11y description must include active diagnostic: {:?}",
        updates_row["description"]
    );
    let vis_row = a11y_node(&tree, &row_key("sidebar.initialVisibility"))
        .expect("sidebar.initialVisibility row");
    assert!(
        vis_row["description"]
            .as_str()
            .is_some_and(|d| d.contains("takes effect at the next start")),
        "sidebar.initialVisibility a11y description must include active diagnostic: {:?}",
        vis_row["description"]
    );
}

/// Opens Settings on macOS with `sidebar.rowDensity` pinned in `shaman.jsonc` and returns the runtime, recorded OS
/// clipboard sink, and formatted label for that Config Document.
fn open_settings_with_pinned_row_density() -> (
    Runtime<Window>,
    Replies<Desktop>,
    crate::os::Recorded,
    String,
) {
    let open = Opening::new().open();
    let mut rt = open.rt;
    let recorded = open.recorded;
    rt.update(|window, _| window.platform = Platform::Mac);
    let replies = running(&mut rt);
    land(&mut rt, answered());

    let config_file = test_config_file("shaman.jsonc");
    let expected_label = local_workspace_paths(&rt.state).label(&config_file);
    let mut snap = SettingsSnapshot::default();
    snap.settings.sidebar.row_density = SidebarRowDensity::Balanced;
    snap.pinned
        .insert("sidebar.rowDensity".to_owned(), config_file);
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snap)));
    settled(&mut rt);

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    (rt, replies, recorded, expected_label)
}

#[test]
fn metadata_disclosure_wording_optimistic_pin_a11y_and_close_clears_state() {
    let (mut rt, _replies, _recorded, expected_label) = open_settings_with_pinned_row_density();

    // Row 0 is `updates.mode`. Initially disclosures are collapsed.
    assert_eq!(focused(&rt).as_deref(), Some("settings-row-updates.mode"));
    assert!(find(&rt, &row_disclosure_key("updates.mode")).is_none());
    let tree = rt.accessibility_json();
    let updates_row = a11y_node(&tree, &row_key("updates.mode")).expect("updates.mode row");
    assert!(!a11y_states(updates_row).contains(&"expanded"));
    assert!(
        updates_row["description"]
            .as_str()
            .is_some_and(|d| !d.contains("details expanded"))
    );

    // Pressing bare `i` expands `updates.mode`'s metadata disclosure (unpinned, Server scope, ReadOnly sidekicks).
    send_char(&mut rt, 'i', BARE);
    assert!(find(&rt, &row_disclosure_key("updates.mode")).is_some());
    let updates_disc_text = text_of(&rt, &row_disclosure_key("updates.mode"));
    assert!(
        updates_disc_text.contains("updates.mode"),
        "{updates_disc_text}"
    );
    assert!(
        updates_disc_text.contains("Built-in default"),
        "{updates_disc_text}"
    );
    assert!(
        updates_disc_text.contains("Default: Auto"),
        "{updates_disc_text}"
    );
    assert!(
        updates_disc_text.contains("Applies: on the server"),
        "{updates_disc_text}"
    );
    assert!(
        updates_disc_text
            .contains("Sidekicks: read only, since whether Shaman keeps itself up to date"),
        "{updates_disc_text}"
    );

    // Optimistic first pin of an unpinned row shows `"Saving pin…"` until the Server's snapshot names its document.
    send_key(&mut rt, Key::Right, BARE);
    assert!(
        text_of(&rt, &row_disclosure_key("updates.mode")).contains("Saving pin…"),
        "optimistic first pin must not show incomplete 'Pinned' before document path lands"
    );

    // Row a11y description and expanded state reflect the open disclosure.
    let tree = rt.accessibility_json();
    let updates_row = a11y_node(&tree, &row_key("updates.mode")).expect("updates.mode row");
    assert!(a11y_states(updates_row).contains(&"expanded"));
    assert!(
        updates_row["description"]
            .as_str()
            .is_some_and(|d| d.contains("details expanded")),
        "expanded row description must include expanded state: {:?}",
        updates_row["description"]
    );

    // Verify `sidebar.rowDensity`'s real accessibility node exposes its role, name, discoverable `i` shortcut, and
    // collapsed state while keeping the pointer-only `i` icon hidden inside the leaf row (#1015 §8.2).
    scroll_list_to(&mut rt, &row_key("sidebar.rowDensity"));
    let tree = rt.accessibility_json();
    let density_before =
        a11y_node(&tree, &row_key("sidebar.rowDensity")).expect("sidebar.rowDensity in a11y tree");
    assert_eq!(density_before["role"], "list-box-option");
    assert_eq!(density_before["name"], "Sidebar row density");
    assert_eq!(
        density_before["shortcut"],
        format_chord(Platform::Mac, DETAILS_TOGGLE_CHORD)
    );
    assert!(!a11y_states(density_before).contains(&"expanded"));
    assert!(
        a11y_node(&tree, &row_info_key("sidebar.rowDensity")).is_none(),
        "pointer-only `i` icon stays hidden inside the leaf row"
    );
    let info_toggle = element(&rt, &row_info_key("sidebar.rowDensity"));
    assert_eq!(info_toggle.role, "button");
    assert_eq!(
        info_toggle.label.as_deref(),
        Some("Details for Sidebar row density")
    );
    press(&mut rt, &row_info_key("sidebar.rowDensity"));
    let tree = rt.accessibility_json();
    let density_after =
        a11y_node(&tree, &row_key("sidebar.rowDensity")).expect("sidebar.rowDensity in a11y tree");
    assert!(
        a11y_states(density_after).contains(&"expanded"),
        "pressing the info toggle exposes expanded state on the row's a11y node"
    );
    assert!(
        find(&rt, &row_disclosure_key("updates.mode")).is_some(),
        "first row disclosure stays open independently"
    );
    assert!(find(&rt, &row_disclosure_key("sidebar.rowDensity")).is_some());
    let density_disc_text = text_of(&rt, &row_disclosure_key("sidebar.rowDensity"));
    assert!(
        density_disc_text.contains("sidebar.rowDensity"),
        "{density_disc_text}"
    );
    assert!(
        density_disc_text.contains(&format!("Pinned in {expected_label}")),
        "{density_disc_text}"
    );
    assert!(
        density_disc_text.contains("Default: Detailed"),
        "{density_disc_text}"
    );
    assert!(
        density_disc_text.contains("Applies: in every client"),
        "{density_disc_text}"
    );
    assert!(
        density_disc_text.contains("Sidekicks: read and change"),
        "{density_disc_text}"
    );

    // Check Switch default formatting ("On" / "Off") and Hidden sidekick phrasing on `serving.enabled` in Remote access.
    rt.update(|window, tx| window.show_settings_group(SettingGroup::RemoteAccess, false, tx));
    rt.frame(0.0);
    scroll_list_to(&mut rt, &row_key("serving.enabled"));
    press(&mut rt, &row_info_key("serving.enabled"));
    let serving_disc_text = text_of(&rt, &row_disclosure_key("serving.enabled"));
    assert!(
        serving_disc_text.contains("Default: Off"),
        "{serving_disc_text}"
    );
    assert!(
        serving_disc_text.contains("Sidekicks: hidden from them"),
        "{serving_disc_text}"
    );

    // Closing and reopening Settings clears all expanded disclosures.
    rt.update(|window, tx| window.close_settings(tx));
    rt.frame(0.0);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    assert!(find(&rt, &row_disclosure_key("updates.mode")).is_none());
    assert!(find(&rt, &row_disclosure_key("sidebar.rowDensity")).is_none());
}

#[test]
fn metadata_disclosure_tab_order_copy_and_selection_preservation() {
    let (mut rt, _replies, recorded, _expected_label) = open_settings_with_pinned_row_density();

    // Expand both row 0 (`updates.mode`) via `i` and row 2 (`sidebar.rowDensity`) via pointer, leaving row 2 selected.
    send_char(&mut rt, 'i', BARE);
    scroll_list_to(&mut rt, &row_key("sidebar.rowDensity"));
    press(&mut rt, &row_info_key("sidebar.rowDensity"));

    // The full #1015 §8.2 Tab cycle (`Close` <-> rail <-> `Check now` <-> selected row <-> expanded `Copy` buttons)
    // must hold in both forward and backward directions with macOS Keyboard Navigation (Full Keyboard Access) both
    // OFF and ON — never letting row 0's `Copy` precede row 2 or skipping required stops.
    let shift = Mods {
        shift: true,
        ..BARE
    };
    let density_idx = rt.state.settings.selected_row(SettingGroup::General);
    for fka in [false, true] {
        rt.set_full_keyboard_access(fka);
        rt.frame(0.0);
        assert_eq!(
            focused(&rt).as_deref(),
            Some("settings-row-sidebar.rowDensity"),
            "fka={fka}: starts on selected row"
        );
        for expected in [
            "settings-update-check",
            "settings-nav-general",
            SETTINGS_CLOSE_KEY,
            "settings-copy-key-sidebar.rowDensity",
            "settings-copy-key-updates.mode",
            "settings-row-sidebar.rowDensity",
        ] {
            send_key(&mut rt, Key::Tab, shift);
            assert_eq!(
                focused(&rt).as_deref(),
                Some(expected),
                "fka={fka}: Shift+Tab stop mismatch"
            );
        }
        for expected in [
            "settings-copy-key-updates.mode",
            "settings-copy-key-sidebar.rowDensity",
            SETTINGS_CLOSE_KEY,
            "settings-nav-general",
            "settings-update-check",
            "settings-row-sidebar.rowDensity",
        ] {
            send_key(&mut rt, Key::Tab, BARE);
            assert_eq!(
                focused(&rt).as_deref(),
                Some(expected),
                "fka={fka}: Tab stop mismatch"
            );
        }
    }

    // Activate `Copy` on `updates.mode` (row 0) via keyboard while `sidebar.rowDensity` (row 2) is selected: copies
    // `updates.mode` without altering the remembered listbox selection (`Shift+Tab` returns to `sidebar.rowDensity`).
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some("settings-copy-key-updates.mode")
    );
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(*recorded.copied.borrow(), vec!["updates.mode".to_owned()]);
    assert_eq!(
        rt.state.settings.selected_row(SettingGroup::General),
        density_idx,
        "activating another row's Copy button must not alter the remembered listbox selection"
    );
    send_key(&mut rt, Key::Tab, shift);
    assert_eq!(
        focused(&rt).as_deref(),
        Some("settings-row-sidebar.rowDensity"),
        "returning to the listbox after copying another row's key lands on the still-selected row"
    );

    // Tab to `sidebar.rowDensity`'s `Copy` button; verify its a11y role & name, activate via Return, and check polite
    // announcement.
    send_key(&mut rt, Key::Tab, BARE);
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some("settings-copy-key-sidebar.rowDensity")
    );
    let tree = rt.accessibility_json();
    let copy_node =
        a11y_node(&tree, &row_copy_key("sidebar.rowDensity")).expect("Copy button in a11y tree");
    assert_eq!(copy_node["role"], "button");
    assert_eq!(copy_node["name"], "Copy sidebar.rowDensity");

    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        *recorded.copied.borrow(),
        vec!["updates.mode".to_owned(), "sidebar.rowDensity".to_owned()]
    );
    let tree = rt.accessibility_json();
    assert_eq!(
        announced_words(&tree).as_deref(),
        Some("Copied sidebar.rowDensity")
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Pointer-clicking `Copy` on `updates.mode` also copies its key without changing the selected row.
    scroll_list_to(&mut rt, &row_copy_key("updates.mode"));
    press(&mut rt, &row_copy_key("updates.mode"));
    assert_eq!(
        *recorded.copied.borrow(),
        vec![
            "updates.mode".to_owned(),
            "sidebar.rowDensity".to_owned(),
            "updates.mode".to_owned()
        ]
    );
    assert_eq!(
        rt.state.settings.selected_row(SettingGroup::General),
        density_idx
    );
    assert_eq!(
        announced_words(&rt.accessibility_json()).as_deref(),
        Some("Copied updates.mode")
    );
}

// ---- #1020: TextList Open Settings and Directory Browser (FromListEditor) integration ----

#[test]
fn relay_command_opens_this_machines_entries() {
    let (mut rt, _replies) = attached_window(Platform::Mac);
    rt.update(|w, tx| {
        assert!(w.run_command(
            shaman_client_model::commands::SemanticCommandId::RelayOpen,
            tx
        ))
    });
    rt.frame(0.);
    assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess);
    assert!(find(&rt, "relay-entry-address").is_some());
}

#[test]
fn renewal_opens_only_on_request_and_browser_failure_keeps_both_secrets_usable() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let recorded = opened.recorded;
    crate::testing::pose(&mut rt, "settings-relay-login");
    settled(&mut rt);
    assert!(recorded.opened.borrow().is_empty());
    assert!(rect(&rt, "relay-login-warning").h > rect(&rt, "relay-login-code").h);
    assert!(text_of(&rt, "relay-login-warning").contains("alex"));
    recorded.fail_links.set(true);
    scroll_list_to(&mut rt, "relay-login-browser");
    press(&mut rt, "relay-login-browser");
    assert_eq!(
        recorded.opened.borrow().as_slice(),
        ["https://example.org/device"]
    );
    assert!(text_of(&rt, "relay-login-browser-error").contains("any device"));
    for key in ["relay-copy-website", "relay-copy-code", "relay-login-back"] {
        scroll_list_to(&mut rt, key);
        press(&mut rt, key);
    }
    assert_eq!(
        recorded.copied.borrow().as_slice(),
        ["https://example.org/device", "SAMP-LE42"]
    );
    assert!(find(&rt, "relay-login-code").is_none());
    crate::testing::pose(&mut rt, "settings-relay-browser-failed");
    settled(&mut rt);
    assert_eq!(text_of(&rt, "relay-login-code"), "SAMP-LE42");
}

#[test]
fn expired_renewal_preserves_the_working_account_and_offers_no_automatic_retry() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-relay-expired");
    settled(&mut rt);
    assert!(find(&rt, "relay-login-code").is_none());
    assert!(text_of(&rt, "relay-summary-https://relay.example").contains("alex"));
    assert!(find(&rt, "relay-entry-notice").is_none());
    assert!(text_of(&rt, "relay-failure-https://relay.example").contains("Code expired"));
    assert!(!rt.state.model.access_reading().entries.busy());
}

#[test]
fn account_review_from_another_settings_group_focuses_login_not_removal() {
    let mut rt = Opening::new().open().rt;
    let _replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-relays");
    rt.update(|w, tx| w.show_settings_group(SettingGroup::General, false, tx));
    settled(&mut rt);
    assert_eq!(rt.state.settings.group, SettingGroup::General);
    rt.update(|w, tx| w.recover_at_relay(tx, "https://relay.example"));
    settled(&mut rt);
    assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess);
    assert_eq!(
        focused(&rt).as_deref(),
        Some("relay-login-https://relay.example")
    );
}

#[test]
fn unreachable_relay_has_no_renewal_button() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-relays");
    let mut listing = rt.state.model.access_reading().relays.clone().unwrap();
    listing.revision += 1;
    listing.relays[0].state = shaman_protocol::RelayState::Unreachable;
    land(&mut rt, server(ManagedEvent::Relays(listing)));
    settled(&mut rt);
    assert!(text_of(&rt, "relay-summary-https://relay.example").contains("Waiting for relay"));
    assert!(find(&rt, "relay-login-https://relay.example").is_none());
    assert!(find(&rt, "relay-login-https://west.example").is_some());
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::RelayEntries(_))))
    );
}

#[test]
fn a_login_started_elsewhere_needs_a_press_and_settlement_retires_late_replies() {
    use shaman_client_model::relays::{Answer, LoginAnswer, Operation, Outcome};
    use shaman_protocol::{
        RelayLogin, RelayLoginInstructions, RelayLoginOutcome, RelayLoginStanding,
    };
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-relays");
    settled(&mut rt);
    let mut listing = rt.state.model.access_reading().relays.clone().unwrap();
    let login = RelayLogin {
        attempt: uuid::Uuid::from_u128(77),
        outcome: RelayLoginOutcome::Pending,
        instructions: Some(RelayLoginInstructions {
            verification_uri: "https://example.org/device".into(),
            user_code: "SAMP-LE42".into(),
        }),
    };
    listing.revision += 1;
    let address = listing.relays[0].address.clone();
    listing.relays[0].login = Some(login.clone());
    land(
        &mut rt,
        server(ManagedEvent::Relays(listing.public_progress())),
    );
    settled(&mut rt);
    assert!(find(&rt, "relay-login-code").is_none());
    let key = "relay-login-https://relay.example";
    scroll_list_to(&mut rt, key);
    press(&mut rt, key);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::RelayEntries(request)) => Some(request),
            _ => None,
        })
        .expect("deliberately reveal the pending renewal");
    assert!(matches!(
        request.operation,
        Operation::Login { afresh: false, .. }
    ));
    let reply = Answer {
        ticket: request.ticket,
        outcome: Outcome::Login(Box::new(LoginAnswer {
            address,
            problem: None,
            refreshed: Some(listing.public_progress()),
            result: Ok(RelayLoginStanding::UnderWay { login }),
        })),
    };
    crate::testing::hand(&mut rt, RuntimeEvent::RelayEntries(reply.clone()));
    settled(&mut rt);
    assert_eq!(text_of(&rt, "relay-login-code"), "SAMP-LE42");
    assert!(asked(&mut replies).into_iter().any(|ask| {
        matches!(ask, Ask::Runtime(RuntimeRequest::RelayEntries(request))
            if matches!(request.operation, Operation::Follow(..)))
    }));
    listing.revision += 1;
    let row = &mut listing.relays[0];
    let mut account = row.account.clone().unwrap();
    account.username = "jules".into();
    row.account = Some(account.clone());
    row.login.as_mut().unwrap().outcome = RelayLoginOutcome::Done { account };
    land(
        &mut rt,
        server(ManagedEvent::Relays(listing.public_progress())),
    );
    crate::testing::hand(&mut rt, RuntimeEvent::RelayEntries(reply));
    settled(&mut rt);
    assert!(find(&rt, "relay-login-code").is_none());
    assert!(text_of(&rt, "relay-summary-https://relay.example").contains("jules"));
    assert!(!asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::RelayEntries(_) | RuntimeRequest::MutateSetting { .. })
    )));
}

#[test]
fn relay_reviews_are_retired_by_another_clients_pin_and_the_action_opens_configuration() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-relays");
    settled(&mut rt);
    let key = "relay-entry-action-https://relay.example";
    scroll_list_to(&mut rt, key);
    press(&mut rt, key);
    assert!(rt.state.model.access_reading().entries.review.is_some());
    let mut list = rt.state.model.access_reading().relays.clone().unwrap();
    list.revision += 1;
    list.relays[0].pinned_in = Some("shaman.jsonc".into());
    rt.update(|w, _| crate::fixtures::relay_listing(w, list));
    rt.frame(0.);
    assert!(rt.state.model.access_reading().entries.review.is_none());
    assert!(text_of(&rt, "relay-entry-notice").contains("Relays changed"));
    crate::testing::pose(&mut rt, "settings-relay-pinned");
    settled(&mut rt);
    scroll_list_to(&mut rt, key);
    press(&mut rt, key);
    assert_eq!(focused(&rt), Some(row_key("serving.relays")));
}

#[test]
fn pinned_relay_serving_is_a_separate_reviewed_choice() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-relay-serving");
    settled(&mut rt);
    let key = "relay-serve-https://relay.example";
    assert!(text_of(&rt, "relay-serve-warning-https://relay.example").contains("pairings remain"));
    scroll_list_to(&mut rt, key);
    press(&mut rt, key);
    let operation = asked(&mut replies).into_iter().find_map(|ask| match ask {
        Ask::Runtime(RuntimeRequest::RelayEntries(request)) => Some(request.operation),
        _ => None,
    });
    assert!(matches!(
        operation,
        Some(shaman_client_model::relays::Operation::Serve(review)) if !review.on
    ));
}

#[test]
fn unacknowledged_removal_explains_the_remaining_login() {
    use shaman_client_model::relays::{Answer, Outcome};
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-relay-removal");
    settled(&mut rt);
    let key = "relay-entry-action-https://relay.example";
    let warning = text_of(&rt, "relay-warning-https://relay.example");
    assert!(
        warning.contains("alex") && warning.contains("Serve through · On"),
        "{warning}"
    );
    scroll_list_to(&mut rt, key);
    press(&mut rt, key);
    rt.update(|w, tx| {
        let request = w.model.take_relay_request().unwrap();
        w.relay_answer(
            Answer {
                ticket: request.ticket,
                outcome: Outcome::Removed(Ok(shaman_protocol::RelayRemoval {
                    address: "https://relay.example".into(),
                    acknowledged: false,
                    held_login: true,
                    address_unusable: false,
                })),
            },
            tx,
        );
    });
    rt.frame(0.);
    let notice = text_of(&rt, "relay-entry-notice");
    assert!(
        notice.contains("did not answer") && notice.contains("operator"),
        "{notice}"
    );
}

#[test]
fn text_list_workspace_roots_and_serving_relays_add_remove_validate_announce_and_reset() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // 1. Source control: `workspace.roots` shows inline add bar + `Browse…`.
    press(&mut rt, &nav_key(SettingGroup::SourceControl));
    let roots_key = shaman_protocol::settings::keys::WORKSPACE_ROOTS;
    assert!(find(&rt, &row_key(roots_key)).is_some());
    assert!(find(&rt, &row_list_input_key(roots_key)).is_some());
    assert!(find(&rt, &row_list_add_key(roots_key)).is_some());
    assert!(find(&rt, &row_list_browse_key(roots_key)).is_some());
    assert!(find(&rt, &row_list_entry_key(roots_key, 0)).is_none());

    // Select `workspace.roots` and press Enter to focus the add input.
    let roots_idx = group_rows(SCHEMA, SettingGroup::SourceControl)
        .iter()
        .position(|d| d.key == roots_key)
        .expect("workspace.roots in Source control");
    rt.update(move |w, tx| w.focus_setting_row(roots_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_input_key(roots_key).as_str())
    );

    // Invalid relative path is refused inline with an assertive announcement and no mutation.
    send_text(&mut rt, "relative/path");
    send_key(&mut rt, Key::Enter, BARE);
    assert!(setting_mutations(&mut replies).is_empty());
    let err_text = text_of(&rt, &row_error_key(roots_key));
    assert!(
        err_text.contains("relative/path"),
        "expected inline refusal for relative path, got {err_text:?}"
    );
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some(err_text.as_str()));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));

    // Editing clears the stale validation error.
    send_key(&mut rt, Key::Backspace, BARE);
    assert!(find(&rt, &row_error_key(roots_key)).is_none());

    // Valid tilde path commits immediately via Enter, clears input, renders monospace row, and announces politely.
    rt.update(|w, _| {
        sync_edit(w.settings.list_input_mut(roots_key), "  ~/Projects  ");
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    let (req_1, mut_1) = edits[0].clone();
    assert_eq!(
        mut_1,
        SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/Projects".to_owned()]),
        }
    );
    assert_eq!(rt.state.settings.list_input(roots_key).text, "");
    assert!(
        text_of(&rt, &row_list_entry_key(roots_key, 0)).contains("~/Projects"),
        "entry 0 should show ~/Projects: {:?}",
        text_of(&rt, &row_list_entry_key(roots_key, 0))
    );
    assert!(find(&rt, &row_list_remove_key(roots_key, 0)).is_some());
    assert!(find(&rt, &row_dot_key(roots_key)).is_some());
    assert!(find(&rt, &row_reset_key(roots_key)).is_some());
    let tree = rt.accessibility_json();
    assert_eq!(announced_words(&tree).as_deref(), Some("Added ~/Projects"));
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Land the server confirmation for req_1.
    let mut snap = SettingsSnapshot::default();
    snap.settings.workspace.roots = vec!["~/Projects".to_owned()];
    snap.pinned.insert(
        roots_key.to_owned(),
        std::path::PathBuf::from("shaman.jsonc"),
    );
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: req_1,
            snapshot: Box::new(snap),
        }),
    );

    // The row grows by the entry on a spring, and the rows beneath it move down with it.
    rt.frame(1.0);
    // Duplicate entry is refused inline (assertive) with zero mutation.
    rt.update(|w, _| {
        sync_edit(w.settings.list_input_mut(roots_key), "~/Projects");
    });
    rt.frame(0.0);
    press(&mut rt, &row_list_add_key(roots_key));
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(
        text_of(&rt, &row_error_key(roots_key)),
        "~/Projects is already listed."
    );
    let tree = rt.accessibility_json();
    assert_eq!(
        announced_words(&tree).as_deref(),
        Some("~/Projects is already listed.")
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));

    // Add a platform-rooted absolute path via `Add` button, then simulate a save failure to verify rollback.
    let abs_dir = if cfg!(windows) {
        r"C:\Projects\beta"
    } else {
        "/home/user/beta"
    };
    rt.update(|w, _| {
        sync_edit(w.settings.list_input_mut(roots_key), abs_dir);
    });
    rt.frame(0.0);
    press(&mut rt, &row_list_add_key(roots_key));
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    let (fail_req, fail_mut) = edits[0].clone();
    assert_eq!(
        fail_mut,
        SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/Projects".to_owned(), abs_dir.to_owned()]),
        }
    );
    assert!(
        text_of(&rt, &row_list_entry_key(roots_key, 1)).contains(abs_dir),
        "entry 1 should show {abs_dir:?}: {:?}",
        text_of(&rt, &row_list_entry_key(roots_key, 1))
    );
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutationFailed {
            request_id: fail_req,
            error: "server down".to_owned(),
        }),
    );
    assert!(
        find(&rt, &row_list_entry_key(roots_key, 1)).is_none(),
        "failed add must roll back optimistic entry"
    );
    assert_eq!(text_of(&rt, &row_error_key(roots_key)), SAVE_FAILED_MESSAGE);

    // Removing the remaining entry commits an empty pinned list and announces politely.
    press(&mut rt, &row_list_remove_key(roots_key, 0));
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::WorkspaceRoots {
            value: Some(Vec::new()),
        }
    );
    assert!(find(&rt, &row_list_entry_key(roots_key, 0)).is_none());
    let tree = rt.accessibility_json();
    assert_eq!(
        announced_words(&tree).as_deref(),
        Some("Removed ~/Projects")
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-polite"));

    // Reset (⌘D on the row) sends schema reset and clears both add input and any validation error.
    rt.update(|w, _| {
        sync_edit(w.settings.list_input_mut(roots_key), "relative/bad");
    });
    rt.frame(0.0);
    press(&mut rt, &row_list_add_key(roots_key));
    assert!(find(&rt, &row_error_key(roots_key)).is_some());
    rt.update(move |w, tx| w.focus_setting_row(roots_idx, true, tx));
    rt.frame(0.0);
    send_char(&mut rt, 'd', primary_mods(Platform::Mac));
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].1, SettingMutation::WorkspaceRoots { value: None });
    assert_eq!(rt.state.settings.list_input(roots_key).text, "");
    assert!(find(&rt, &row_error_key(roots_key)).is_none());

    // 2. Remote access: `serving.relays` has NO `Browse…`, validates relay URLs, and refuses canonical duplicates.
    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    let relays_key = shaman_protocol::settings::keys::SERVING_RELAYS;
    scroll_list_to(&mut rt, &row_key(relays_key));
    assert!(find(&rt, &row_list_input_key(relays_key)).is_some());
    assert!(find(&rt, &row_list_add_key(relays_key)).is_some());
    assert!(
        find(&rt, &row_list_browse_key(relays_key)).is_none(),
        "serving.relays does not name directories and must omit Browse…"
    );

    let relays_idx = group_rows(SCHEMA, SettingGroup::RemoteAccess)
        .iter()
        .position(|d| d.key == relays_key)
        .expect("serving.relays in Remote access");
    rt.update(move |w, tx| w.focus_setting_row(relays_idx, true, tx));
    rt.frame(0.0);
    rt.update(|w, _| {
        sync_edit(
            w.settings.list_input_mut(relays_key),
            "https://relay.example.com",
        );
    });
    rt.frame(0.0);
    scroll_list_to(&mut rt, &row_list_add_key(relays_key));
    press(&mut rt, &row_list_add_key(relays_key));
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::ServingRelays {
            value: Some(vec!["https://relay.example.com".to_owned()]),
        }
    );
    assert_eq!(
        text_of(&rt, &row_list_entry_key(relays_key, 0)),
        "https://relay.example.com"
    );

    // Canonical duplicate (uppercase host + trailing slash) is refused inline with zero mutation.
    rt.update(|w, _| {
        sync_edit(
            w.settings.list_input_mut(relays_key),
            "HTTPS://RELAY.EXAMPLE.COM/",
        );
    });
    rt.frame(0.0);
    // The entry just added stands above it, and may have moved it out of view.
    scroll_list_to(&mut rt, &row_list_add_key(relays_key));
    settled(&mut rt);
    press(&mut rt, &row_list_add_key(relays_key));
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(
        text_of(&rt, &row_error_key(relays_key)),
        "HTTPS://RELAY.EXAMPLE.COM/ is already listed."
    );
}

#[test]
fn text_list_directory_browser_targets_local_under_remote_landing_commits_refuses_duplicates_and_restores_focus()
 {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let local_root = std::path::PathBuf::from(if cfg!(windows) {
        r"C:\Users\alice\local-work"
    } else {
        "/Users/alice/local-work"
    });
    let chosen_dir = local_root.join("repo-a");
    let remote_dir = std::path::PathBuf::from("/srv/studio/remote-work");

    // Seed local Landing workspace, then turn the Landing's Origin to a Remote!
    let resolved_dir = |path: std::path::PathBuf| shaman_protocol::ResolvedWorkspace {
        workspace: shaman_protocol::Workspace::directory(path.clone()),
        execution_directory: Some(shaman_protocol::ExecutionDirectory { path }),
        execution_status: shaman_protocol::ExecutionDirectoryStatus::Available,
        checkout: None,
        checkouts: Vec::new(),
    };
    rt.update(|w, _| {
        w.model.stand_landing_in(resolved_dir(local_root.clone()));
        fixtures::landing_moved(w, Origin::Remote("studio".to_owned()));
        w.model.stand_landing_in(resolved_dir(remote_dir.clone()));
    });
    rt.frame(0.0);
    assert_eq!(
        *rt.state.model.landing_origin(),
        Origin::Remote("studio".to_owned())
    );

    rt.update(|w, tx| w.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    press(&mut rt, &nav_key(SettingGroup::SourceControl));
    let roots_key = shaman_protocol::settings::keys::WORKSPACE_ROOTS;
    let roots_idx = group_rows(SCHEMA, SettingGroup::SourceControl)
        .iter()
        .position(|d| d.key == roots_key)
        .expect("workspace.roots in Source control");
    rt.update(move |w, tx| w.focus_setting_row(roots_idx, true, tx));
    rt.frame(0.0);

    // Clicking Browse… opens Directory Browser stacked above Settings targeting Origin::Local at local_root.
    press(&mut rt, &row_list_browse_key(roots_key));
    assert!(
        rt.state.settings.is_open(),
        "Settings stays open underneath"
    );
    assert!(rt.state.model.directory_browser().opened_from_list_editor());
    assert_eq!(*rt.state.model.directory_browser().server(), Origin::Local);
    assert_eq!(
        text_of(&rt, "directory-browser-title"),
        shaman_protocol::settings::WORKSPACE_ROOTS_LIST.label()
    );
    assert!(
        find(&rt, "directory-browser-origin").is_none(),
        "FromListEditor browses local Server and must not display Remote landing label"
    );

    let (list_origin, listing_id, list_path) = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory {
                origin,
                listing_id,
                request,
            }) => Some((origin, listing_id, request.path)),
            _ => None,
        })
        .expect("expected ListDirectory ask");
    assert_eq!(list_origin, Origin::Local);
    assert_eq!(
        list_path, local_root,
        "FromListEditor must start where the local Landing would start a Session"
    );

    // Deliver listing and choose `repo-a` -> commits immediately, closes browser, keeps Settings open, focuses Browse….
    land(
        &mut rt,
        handed(RuntimeEvent::DirectoryListed {
            listing_id,
            result: Ok(shaman_protocol::DirectoryListing {
                root: local_root.clone(),
                parent: local_root.parent().map(std::path::PathBuf::from),
                source_control: shaman_protocol::DirectorySourceControl::Plain,
                children: vec![shaman_protocol::ChildDirectory {
                    name: "repo-a".to_owned(),
                    path: chosen_dir.clone(),
                    source_control: shaman_protocol::DirectorySourceControl::Plain,
                    hidden: false,
                }],
            }),
        }),
    );
    press(&mut rt, "directory-browser-row-1");
    assert!(
        text_of(&rt, "directory-browser-choose").starts_with("Add repo-a"),
        "expected 'Add repo-a' button, got {:?}",
        text_of(&rt, "directory-browser-choose")
    );
    press(&mut rt, "directory-browser-choose");

    assert!(!rt.state.model.directory_browser().is_open());
    assert!(rt.state.settings.is_open());
    let chosen_str = chosen_dir.to_string_lossy().into_owned();
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::WorkspaceRoots {
            value: Some(vec![chosen_str.clone()]),
        }
    );
    assert!(
        text_of(&rt, &row_list_entry_key(roots_key, 0)).contains(&chosen_str),
        "entry 0 should show {chosen_str:?}: {:?}",
        text_of(&rt, &row_list_entry_key(roots_key, 0))
    );
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_browse_key(roots_key).as_str()),
        "confirming Directory Browser must restore focus to Browse…"
    );

    // The row grows by the entry on a spring, and the rows beneath it move down with it.
    rt.frame(1.0);
    // Reopen Browse… and choose the SAME already-listed directory -> refused inline, zero mutation, focus on Browse….
    press(&mut rt, &row_list_browse_key(roots_key));
    let dup_listing_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory { listing_id, .. }) => Some(listing_id),
            _ => None,
        })
        .expect("expected ListDirectory ask");
    land(
        &mut rt,
        handed(RuntimeEvent::DirectoryListed {
            listing_id: dup_listing_id,
            result: Ok(shaman_protocol::DirectoryListing {
                root: local_root.clone(),
                parent: local_root.parent().map(std::path::PathBuf::from),
                source_control: shaman_protocol::DirectorySourceControl::Plain,
                children: vec![shaman_protocol::ChildDirectory {
                    name: "repo-a".to_owned(),
                    path: chosen_dir.clone(),
                    source_control: shaman_protocol::DirectorySourceControl::Plain,
                    hidden: false,
                }],
            }),
        }),
    );
    press(&mut rt, "directory-browser-row-1");
    press(&mut rt, "directory-browser-choose");
    assert!(!rt.state.model.directory_browser().is_open());
    assert!(rt.state.settings.is_open());
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(
        text_of(&rt, &row_error_key(roots_key)),
        format!("{chosen_str} is already listed.")
    );
    let tree = rt.accessibility_json();
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_browse_key(roots_key).as_str())
    );

    // Reopen Browse… and press Escape -> closes browser with zero mutation, keeps Settings open, focuses Browse….
    press(&mut rt, &row_list_browse_key(roots_key));
    assert!(rt.state.model.directory_browser().is_open());
    let _ = asked(&mut replies);
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.directory_browser().is_open());
    assert!(rt.state.settings.is_open());
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_browse_key(roots_key).as_str()),
        "Escape from Directory Browser must restore focus to Browse… without closing Settings"
    );
}

#[test]
fn text_list_keyboard_gating_removal_focus_shift_input_isolation_two_step_escape_a11y_and_scene() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let mut snap = SettingsSnapshot::default();
    snap.settings.workspace.roots = vec![
        "~/alpha".to_owned(),
        "~/beta".to_owned(),
        "~/gamma".to_owned(),
    ];
    snap.settings.serving.relays = vec!["https://relay-1.example.com".to_owned()];
    snap.pinned.insert(
        shaman_protocol::settings::keys::WORKSPACE_ROOTS.to_owned(),
        std::path::PathBuf::from("shaman.jsonc"),
    );
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snap)));

    rt.update(|w, tx| w.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let roots_key = shaman_protocol::settings::keys::WORKSPACE_ROOTS;
    let relays_key = shaman_protocol::settings::keys::SERVING_RELAYS;

    // 1. Switch to Source control (row 0 = worktree.autoReclaim selected; workspace.roots unselected).
    press(&mut rt, &nav_key(SettingGroup::SourceControl));
    let sc_rows = group_rows(SCHEMA, SettingGroup::SourceControl);
    let roots_idx = sc_rows
        .iter()
        .position(|d| d.key == roots_key)
        .expect("workspace.roots in SourceControl");
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key(sc_rows[0].key).as_str())
    );
    assert_ne!(roots_idx, 0);

    // Tab through the entire sheet while workspace.roots is unselected: none of its inner controls take focus.
    let mut visited = Vec::new();
    for _ in 0..5 {
        send_key(&mut rt, Key::Tab, BARE);
        visited.push(focused(&rt).unwrap_or_default());
    }
    assert!(
        visited.iter().all(|k| !k.contains(roots_key)),
        "unselected TextList inner controls must stay out of Tab order, visited: {visited:?}"
    );

    // Clicking the unselected TextList row's add input selects the row and focuses the input.
    press(&mut rt, &row_list_input_key(roots_key));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_input_key(roots_key).as_str()),
        "clicking an unselected TextList add input must select the row and focus the input"
    );

    // Return to the row before `workspace.roots` and Arrow Down onto `workspace.roots` (now selected).
    rt.update(move |w, tx| w.focus_setting_row(roots_idx - 1, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(focused(&rt).as_deref(), Some(row_key(roots_key).as_str()));

    // Tab traverses selected row's entry `×` buttons -> add input -> Add -> Browse… -> Close.
    for expected in [
        row_list_remove_key(roots_key, 0),
        row_list_remove_key(roots_key, 1),
        row_list_remove_key(roots_key, 2),
        row_list_input_key(roots_key),
        row_list_add_key(roots_key),
        row_list_browse_key(roots_key),
        SETTINGS_CLOSE_KEY.to_owned(),
    ] {
        send_key(&mut rt, Key::Tab, BARE);
        assert_eq!(
            focused(&rt).as_deref(),
            Some(expected.as_str()),
            "selected TextList Tab sequence mismatch"
        );
    }

    // Check accessible values on workspace.roots (3 folders) and serving.relays (1 entry).
    let tree = rt.accessibility_json();
    let roots_a11y = a11y_node(&tree, &row_key(roots_key)).expect("workspace.roots a11y");
    assert_eq!(roots_a11y["value"], "3 folders");

    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    let tree = rt.accessibility_json();
    let relays_a11y = a11y_node(&tree, &row_key(relays_key)).expect("serving.relays a11y");
    assert_eq!(relays_a11y["value"], "1 entry");

    // Back to Source control (remembers workspace.roots selected); test keyboard removal focus shifting:
    // Start with [~/alpha, ~/beta, ~/gamma].
    press(&mut rt, &nav_key(SettingGroup::SourceControl));
    assert_eq!(focused(&rt).as_deref(), Some(row_key(roots_key).as_str()));
    // Tab to remove-0 (~/alpha) and press Enter -> moves focus to next `×` (now remove-0 = ~/beta).
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_remove_key(roots_key, 0).as_str())
    );
    send_key(&mut rt, Key::Enter, BARE);
    assert!(text_of(&rt, &row_list_entry_key(roots_key, 0)).contains("~/beta"));
    assert!(text_of(&rt, &row_list_entry_key(roots_key, 1)).contains("~/gamma"));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_remove_key(roots_key, 0).as_str()),
        "removing first entry keeps focus on next entry's ×"
    );

    // Tab to remove-1 (~/gamma, last entry) and press Enter -> moves focus to previous `×` (remove-0 = ~/beta).
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_remove_key(roots_key, 1).as_str())
    );
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_remove_key(roots_key, 0).as_str()),
        "removing last entry moves focus to previous entry's ×"
    );
    let tree = rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree, &row_key(roots_key)).unwrap()["value"],
        "1 folder"
    );

    // Press Enter on remove-0 (only remaining entry ~/beta) -> list becomes empty, focus moves to add input.
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_input_key(roots_key).as_str()),
        "removing final entry moves focus to the add input"
    );
    let tree = rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree, &row_key(roots_key)).unwrap()["value"],
        "None"
    );
    let _ = asked(&mut replies);

    // Inside add input: bare `i` types into input (does NOT toggle metadata disclosure), ⌘D does NOT reset.
    send_text(&mut rt, "bad/item");
    send_char(&mut rt, 'd', primary_mods(Platform::Mac));
    assert!(!rt.state.settings.is_info_expanded(roots_key));
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(rt.state.settings.list_input(roots_key).text, "bad/item");

    // Trigger inline validation error, then test 2-step Escape:
    // Step 1: Escape clears draft + error and returns focus to parent row without closing Settings.
    send_key(&mut rt, Key::Enter, BARE);
    assert!(find(&rt, &row_error_key(roots_key)).is_some());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        rt.state.settings.is_open(),
        "first Escape out of TextEdit must keep Settings open"
    );
    assert_eq!(rt.state.settings.list_input(roots_key).text, "");
    assert!(find(&rt, &row_error_key(roots_key)).is_none());
    assert_eq!(focused(&rt).as_deref(), Some(row_key(roots_key).as_str()));

    // Step 2: Second Escape closes Settings.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        !rt.state.settings.is_open(),
        "second Escape closes Settings"
    );

    // Verify `settings-source-control` debug scene renders cleanly.
    crate::testing::pose(&mut rt, "settings-source-control");
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::SourceControl)),
        "Source control"
    );
    assert!(text_of(&rt, &row_list_entry_key(roots_key, 0)).contains("~/Projects"));
    assert!(text_of(&rt, &row_list_entry_key(roots_key, 1)).contains("~/Work"));
    assert!(find(&rt, &row_list_browse_key(roots_key)).is_some());
}

static SYNTHETIC_TEXT_LIST_SCHEMA: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: "test.tagsList",
        label: "Allowed tags",
        description: "Synthetic plain TextList setting",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "a list of lowercase tags",
            spell: |settings| match settings.serving.relays.as_slice() {
                [] => "none".to_owned(),
                items => items.join(", "),
            },
            chosen_at: Some(SettingChoiceSurface::TextList(TextListSettingChoice::new(
                "Allowed tags",
                "add a tag",
                "a lowercase tag without spaces",
                |tag| !tag.is_empty() && tag.chars().all(|c| c.is_ascii_lowercase() || c == '-'),
                |settings| settings.serving.relays.clone(),
                |tags| SettingMutation::ServingRelays { value: Some(tags) },
            ))),
        },
        reset: SettingMutation::ServingRelays { value: None },
    },
    SettingDescriptor {
        key: "test.dirList",
        label: "Extra directories",
        description: "Synthetic directory TextList setting",
        group: SettingGroup::General,
        scope: SettingScope::DESKTOP,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "a list of directories",
            spell: |settings| match settings.workspace.roots.as_slice() {
                [] => "none".to_owned(),
                items => items.join(", "),
            },
            chosen_at: Some(SettingChoiceSurface::TextList(
                TextListSettingChoice::new(
                    "Extra directories",
                    "add a folder",
                    "a path starting with ~",
                    |p| p.starts_with('~'),
                    |settings| settings.workspace.roots.clone(),
                    |dirs| SettingMutation::WorkspaceRoots { value: Some(dirs) },
                )
                .of_directories(),
            )),
        },
        reset: SettingMutation::WorkspaceRoots { value: None },
    },
];

#[test]
fn synthetic_novel_text_list_descriptors_render_and_edit_with_zero_special_casing() {
    let (mut rt, mut replies) = attached_window(Platform::Linux);
    rt.update(|w, tx| {
        w.settings.set_schema(SYNTHETIC_TEXT_LIST_SCHEMA);
        w.open_settings(tx);
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Non-directory synthetic list omits Browse… and reports "None" -> "1 entry" -> "2 entries".
    assert!(find(&rt, &row_key("test.tagsList")).is_some());
    assert!(find(&rt, &row_list_browse_key("test.tagsList")).is_none());
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key("test.tagsList")).unwrap()["value"],
        "None"
    );

    // Directory synthetic list shows Browse… strictly from `names_directories()`.
    assert!(find(&rt, &row_key("test.dirList")).is_some());
    assert!(find(&rt, &row_list_browse_key("test.dirList")).is_some());

    // Add valid tag via Enter, refuse invalid tag, refuse duplicate, add second tag.
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "alpha");
    send_key(&mut rt, Key::Enter, BARE);
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::ServingRelays {
            value: Some(vec!["alpha".to_owned()]),
        }
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key("test.tagsList")).unwrap()["value"],
        "1 entry"
    );

    send_text(&mut rt, "Bad Tag");
    send_key(&mut rt, Key::Enter, BARE);
    assert!(setting_mutations(&mut replies).is_empty());
    assert!(
        text_of(&rt, &row_error_key("test.tagsList")).contains("a lowercase tag without spaces")
    );

    rt.update(|w, _| sync_edit(w.settings.list_input_mut("test.tagsList"), "beta-two"));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key("test.tagsList")).unwrap()["value"],
        "2 entries"
    );

    // Clicking the unselected directory list's Browse… selects the row and opens Directory Browser with its label.
    press(&mut rt, &row_list_browse_key("test.dirList"));
    assert!(rt.state.model.directory_browser().opened_from_list_editor());
    assert_eq!(text_of(&rt, "directory-browser-title"), "Extra directories");
    send_key(&mut rt, Key::Escape, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_list_browse_key("test.dirList").as_str())
    );
}

// ---- #1019: Pure Numeric, Hybrid Numeric, serving.bindAddress custom badge, & Open-row ergonomics ----

#[test]
fn pure_numeric_settings_live_preview_enter_blur_invalid_escape_reset_and_failed_save() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // 1. Experimental: `compaction.scheduled.minimumPenalty` shows integer cents beside live `$X.YY` preview.
    press(&mut rt, &nav_key(SettingGroup::Experimental));
    let penalty_key = "compaction.scheduled.minimumPenalty";
    let penalty_input = row_numeric_input_key(penalty_key);
    let penalty_preview = row_numeric_preview_key(penalty_key);
    assert_eq!(
        text_of(&rt, &penalty_preview),
        "$0.50",
        "built-in default 50 cents previews as $0.50"
    );

    // On a focused Pure Numeric row, ← / → / Space are no-ops; Enter focuses the inline input with text selected.
    let penalty_idx = group_rows(SCHEMA, SettingGroup::Experimental)
        .iter()
        .position(|d| d.key == penalty_key)
        .expect("minimumPenalty in Experimental");
    rt.update(|window, tx| window.focus_setting_row(penalty_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Left, BARE);
    send_key(&mut rt, Key::Right, BARE);
    send_char(&mut rt, ' ', BARE);
    assert_eq!(focused(&rt).as_deref(), Some(row_key(penalty_key).as_str()));
    assert!(
        setting_mutations(&mut replies).is_empty(),
        "←/→/Space on a Pure Numeric row must be no-ops"
    );

    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(focused(&rt).as_deref(), Some(penalty_input.as_str()));
    assert_eq!(
        rt.state
            .settings
            .numeric_draft(penalty_key)
            .expect("draft active")
            .selected(),
        "50"
    );

    // Free typing replaces selected text and updates live preview without committing until Enter or blur.
    send_text(&mut rt, "250");
    assert_eq!(text_of(&rt, &penalty_preview), "$2.50");
    assert!(
        setting_mutations(&mut replies).is_empty(),
        "typing alone must not mutate before Enter or blur"
    );

    // Enter commits valid changed value immediately and updates optimistic a11y value.
    send_key(&mut rt, Key::Enter, BARE);
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    assert_eq!(
        mutations[0].1,
        SettingMutation::CompactionScheduledMinimumPenalty {
            value: Some(PenaltyThreshold::from_cents(250).unwrap()),
        }
    );
    let tree = rt.accessibility_json();
    assert_eq!(
        a11y_node(&tree, &row_key(penalty_key)).unwrap()["value"],
        "$2.50"
    );
    let input_node = a11y_node(&tree, &penalty_input).expect("selected numeric input in a11y tree");
    assert_eq!(input_node["name"], "Minimum in cents");

    // Pressing Enter again with no change sends no duplicate mutation.
    send_key(&mut rt, Key::Enter, BARE);
    assert!(setting_mutations(&mut replies).is_empty());

    // Confirm server snapshot so `compaction.scheduled.minimumPenalty` is pinned at 250 cents.
    let mut snap = SettingsSnapshot::default();
    snap.settings.compaction.scheduled.minimum_penalty = PenaltyThreshold::from_cents(250).unwrap();
    snap.pinned.insert(
        penalty_key.to_owned(),
        std::path::PathBuf::from("shaman.jsonc"),
    );
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: mutations[0].0,
            snapshot: Box::new(snap),
        }),
    );

    // Typing invalid text allows free typing (no error yet, preview disappears), then Enter keeps the draft visible
    // with the schema's inline validation error announced assertively.
    send_text(&mut rt, "x");
    assert!(find(&rt, &penalty_preview).is_none());
    assert!(find(&rt, &row_error_key(penalty_key)).is_none());
    send_key(&mut rt, Key::Enter, BARE);
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(
        text_of(&rt, &row_error_key(penalty_key)),
        "a whole number of cents"
    );
    assert_eq!(
        rt.state
            .settings
            .numeric_draft(penalty_key)
            .expect("invalid draft preserved")
            .text,
        "250x"
    );
    let tree = rt.accessibility_json();
    assert_eq!(
        announced_words(&tree).as_deref(),
        Some("a whole number of cents")
    );
    assert!(a11y_states(a11y_announcer(&tree)).contains(&"live-assertive"));

    // First Escape reverts the invalid draft & clears error, returning focus to the parent row; sheet stays open.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(rt.state.settings.is_open());
    assert_eq!(focused(&rt).as_deref(), Some(row_key(penalty_key).as_str()));
    assert!(rt.state.settings.numeric_draft(penalty_key).is_none());
    assert!(find(&rt, &row_error_key(penalty_key)).is_none());
    assert_eq!(text_of(&rt, &penalty_preview), "$2.50");

    // Blur (Tab out) commits a valid changed value immediately.
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "500");
    send_key(&mut rt, Key::Tab, BARE);
    let blur_mutations = setting_mutations(&mut replies);
    assert_eq!(blur_mutations.len(), 1);
    assert_eq!(
        blur_mutations[0].1,
        SettingMutation::CompactionScheduledMinimumPenalty {
            value: Some(PenaltyThreshold::from_cents(500).unwrap()),
        }
    );

    // Server save failure springs the numeric input back and announces SAVE_FAILED_MESSAGE assertively.
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutationFailed {
            request_id: blur_mutations[0].0,
            error: "offline".to_owned(),
        }),
    );
    assert_eq!(
        text_of(&rt, &row_error_key(penalty_key)),
        SAVE_FAILED_MESSAGE
    );
    assert_eq!(text_of(&rt, &penalty_preview), "$2.50");

    // Invalid draft + Reset (⌘D on the row or clicking Reset) clears draft & error and sends descriptor.reset.
    rt.update(|window, tx| window.focus_setting_row(penalty_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "bad");
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        text_of(&rt, &row_error_key(penalty_key)),
        "a whole number of cents"
    );
    press(&mut rt, &row_reset_key(penalty_key));
    assert!(rt.state.settings.numeric_draft(penalty_key).is_none());
    assert!(find(&rt, &row_error_key(penalty_key)).is_none());
    assert_eq!(text_of(&rt, &penalty_preview), "$0.50");
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::CompactionScheduledMinimumPenalty { value: None }]
    );

    // Check pure numeric rows across both groups.
    press(&mut rt, &nav_key(SettingGroup::Orchestration));
    for (key, expected_label) in [
        ("broker.maxDepth", "Sessions deep"),
        ("broker.maxConcurrentSubagents", "Subagents at once"),
        ("serving.port", "Serving port"),
    ] {
        if key == "serving.port" {
            press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
        }
        assert!(find(&rt, &row_numeric_input_key(key)).is_some(), "{key}");
        assert!(
            find(&rt, &row_numeric_preview_key(key)).is_none(),
            "integer-only {key} must omit redundant preview"
        );
        let idx = group_rows(SCHEMA, rt.state.settings.group)
            .iter()
            .position(|d| d.key == key)
            .unwrap();
        rt.update(|window, tx| window.focus_setting_row(idx, true, tx));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let node = a11y_node(&tree, &row_numeric_input_key(key))
            .unwrap_or_else(|| panic!("selected input for {key} in a11y tree"));
        assert_eq!(node["name"], expected_label);
    }

    // Invalid port on blur keeps draft visible and reports schema bounds error.
    let port_idx = group_rows(SCHEMA, SettingGroup::RemoteAccess)
        .iter()
        .position(|d| d.key == "serving.port")
        .unwrap();
    rt.update(|window, tx| window.focus_setting_row(port_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "70000");
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        text_of(&rt, &row_error_key("serving.port")),
        "a port from 0 to 65535"
    );
    assert!(setting_mutations(&mut replies).is_empty());
}

#[test]
fn hybrid_numeric_settings_commit_seed_and_focus_selected_on_click_arrow_and_space() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // 1. Transcript: `transcript.commandAutoExpand` reads "Off" from schema PlainWords and starts with input hidden.
    press(&mut rt, &nav_key(SettingGroup::Transcript));
    let expand_key = "transcript.commandAutoExpand";
    assert_eq!(text_of(&rt, &row_segment_key(expand_key, 0)), "Off");
    assert!(find(&rt, &row_numeric_input_key(expand_key)).is_none());
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(expand_key)).unwrap()["value"],
        "Off"
    );

    // Clicking the numeric segment immediately commits the schema seed (500ms) and focuses the input with text selected.
    press(&mut rt, &row_segment_key(expand_key, 1));
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::TranscriptCommandAutoExpand {
            value: Some(CommandAutoExpand::AfterMillis(
                CommandAutoExpand::DEFAULT_MILLIS
            )),
        }]
    );
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_numeric_input_key(expand_key).as_str())
    );
    assert_eq!(
        rt.state
            .settings
            .numeric_draft(expand_key)
            .expect("hybrid draft seeded")
            .selected(),
        CommandAutoExpand::DEFAULT_MILLIS.to_string()
    );
    assert_eq!(
        text_of(&rt, &row_numeric_preview_key(expand_key)),
        format!("{}ms", CommandAutoExpand::DEFAULT_MILLIS)
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(expand_key)).unwrap()["value"],
        format!("{}ms", CommandAutoExpand::DEFAULT_MILLIS)
    );

    // Typing replaces the selected seed immediately and Enter commits the custom delay.
    send_text(&mut rt, "250");
    assert_eq!(text_of(&rt, &row_numeric_preview_key(expand_key)), "250ms");
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::TranscriptCommandAutoExpand {
            value: Some(CommandAutoExpand::AfterMillis(250)),
        }]
    );

    // Clicking the already-active numeric segment while its input is focused preserves `draft.focused`, selects all
    // text, and sends no duplicate mutation so typing + Enter commits cleanly without losing focus.
    press(&mut rt, &row_segment_key(expand_key, 1));
    assert!(setting_mutations(&mut replies).is_empty());
    let focused_draft = rt
        .state
        .settings
        .numeric_draft(expand_key)
        .expect("draft remains active after clicking active numeric segment");
    assert!(
        focused_draft.focused,
        "clicking the active numeric segment while focused must preserve TextEdit.focused"
    );
    assert_eq!(focused_draft.selected(), "250");
    send_text(&mut rt, "300");
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::TranscriptCommandAutoExpand {
            value: Some(CommandAutoExpand::AfterMillis(300)),
        }]
    );
    assert!(
        rt.state
            .settings
            .numeric_draft(expand_key)
            .is_some_and(|draft| draft.focused && draft.text == "300")
    );

    // Clicking "Off" while focused in an invalid draft discards the draft cleanly without firing a blur error.
    send_text(&mut rt, "bad");
    press(&mut rt, &row_segment_key(expand_key, 0));
    assert!(find(&rt, &row_numeric_input_key(expand_key)).is_none());
    assert!(find(&rt, &row_error_key(expand_key)).is_none());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::TranscriptCommandAutoExpand {
            value: Some(CommandAutoExpand::Off),
        }]
    );

    // 2. Source control: `worktree.autoReclaim` reads "Off" for its named segment and defaults to 14 days.
    // Stepping ← to Off and then → onto numeric commits seed (14 days) & focuses with text selected.
    press(&mut rt, &nav_key(SettingGroup::SourceControl));
    let reclaim_key = "worktree.autoReclaim";
    assert_eq!(text_of(&rt, &row_segment_key(reclaim_key, 0)), "Off");
    assert_eq!(
        text_of(&rt, &row_numeric_preview_key(reclaim_key)),
        "14 days"
    );
    let reclaim_idx = group_rows(SCHEMA, SettingGroup::SourceControl)
        .iter()
        .position(|d| d.key == reclaim_key)
        .unwrap();
    rt.update(|window, tx| window.focus_setting_row(reclaim_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Left, BARE);
    assert!(find(&rt, &row_numeric_input_key(reclaim_key)).is_none());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::WorktreeAutoReclaim {
            value: Some(AutoReclaim::Off),
        }]
    );
    let mut reclaim_off_snap = SettingsSnapshot::default();
    reclaim_off_snap.settings.worktree.auto_reclaim = AutoReclaim::Off;
    reclaim_off_snap.pinned.insert(
        reclaim_key.to_owned(),
        std::path::PathBuf::from("shaman.jsonc"),
    );
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(reclaim_off_snap)),
    );
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::WorktreeAutoReclaim {
            value: Some(AutoReclaim::AfterDays(14)),
        }]
    );
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_numeric_input_key(reclaim_key).as_str())
    );
    assert_eq!(
        rt.state
            .settings
            .numeric_draft(reclaim_key)
            .expect("reclaim draft")
            .selected(),
        "14"
    );
    assert_eq!(
        text_of(&rt, &row_numeric_preview_key(reclaim_key)),
        "14 days"
    );

    // 3. General: `sidebar.autoSettle` defaults to numeric (3 days), shows "Off" segment, and Space wraps Off -> seed.
    press(&mut rt, &nav_key(SettingGroup::General));
    let settle_key = "sidebar.autoSettle";
    scroll_list_to(&mut rt, &row_key(settle_key));
    assert_eq!(text_of(&rt, &row_segment_key(settle_key, 0)), "Off");
    assert!(find(&rt, &row_numeric_input_key(settle_key)).is_some());
    assert_eq!(text_of(&rt, &row_numeric_preview_key(settle_key)), "3 days");
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(settle_key)).unwrap()["value"],
        "3 days"
    );

    // Enter on an already-numeric Hybrid row focuses the inline input with text selected; first Escape returns to row.
    let settle_idx = group_rows(SCHEMA, SettingGroup::General)
        .iter()
        .position(|d| d.key == settle_key)
        .unwrap();
    rt.update(|window, tx| window.focus_setting_row(settle_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_numeric_input_key(settle_key).as_str())
    );
    assert_eq!(
        rt.state
            .settings
            .numeric_draft(settle_key)
            .expect("enter on already-numeric hybrid row seeds draft")
            .selected(),
        "3"
    );
    send_key(&mut rt, Key::Escape, BARE);
    assert_eq!(focused(&rt).as_deref(), Some(row_key(settle_key).as_str()));

    // Space wraps from numeric -> Off, then Space again commits seed (3 days) & focuses selected.
    send_char(&mut rt, ' ', BARE);
    assert!(find(&rt, &row_numeric_input_key(settle_key)).is_none());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::SidebarAutoSettle {
            value: Some(AutoSettle::Off),
        }]
    );
    // Confirm Off snapshot so numeric.seed() produces 3.
    let mut off_snap = SettingsSnapshot::default();
    off_snap.settings.sidebar.auto_settle = AutoSettle::Off;
    off_snap.pinned.insert(
        settle_key.to_owned(),
        std::path::PathBuf::from("shaman.jsonc"),
    );
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(off_snap)));
    send_char(&mut rt, ' ', BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::SidebarAutoSettle {
            value: Some(AutoSettle::Idle(3)),
        }]
    );
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_numeric_input_key(settle_key).as_str())
    );
    assert_eq!(
        rt.state
            .settings
            .numeric_draft(settle_key)
            .expect("settle draft")
            .selected(),
        "3"
    );
}

#[test]
fn serving_bind_address_custom_config_badge_replacement_and_reset() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let custom_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5));
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.serving.bind_address = custom_ip;
    snapshot.pinned.insert(
        "serving.bindAddress".to_owned(),
        std::path::PathBuf::from("shaman.jsonc"),
    );
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snapshot)));
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    let bind_key = "serving.bindAddress";
    scroll_list_to(&mut rt, &row_key(bind_key));

    // All four named IP choices render as segments.
    for (idx, expected) in ["127.0.0.1", "::1", "0.0.0.0", "::"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(text_of(&rt, &row_segment_key(bind_key, idx)), expected);
    }

    // No segment is selected (no indicator inside the row's control container), and the read-only custom badge is shown.
    assert!(
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.key.as_deref() == Some("indicator"))
            .all(|e| !e.path.contains(bind_key)),
        "no segment indicator should be rendered while a custom IP is pinned"
    );
    assert_eq!(
        text_of(&rt, &row_custom_badge_key(bind_key)),
        "192.168.1.5 · from config"
    );
    let tree = rt.accessibility_json();
    let bind_node = a11y_node(&tree, &row_key(bind_key)).expect("bindAddress a11y node");
    assert_eq!(bind_node["value"], "192.168.1.5, from config");
    assert!(
        bind_node.get("children").is_none(),
        "serving.bindAddress keeps inner controls hidden from a11y tree"
    );

    // Selecting any named choice replaces the custom IP and removes the badge optimistically.
    press(&mut rt, &row_segment_key(bind_key, 2));
    assert!(find(&rt, &row_custom_badge_key(bind_key)).is_none());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        }]
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(bind_key)).unwrap()["value"],
        "0.0.0.0, 3 of 4"
    );

    // Reset restores the built-in default (::) and keeps the custom badge absent.
    press(&mut rt, &row_reset_key(bind_key));
    assert!(find(&rt, &row_custom_badge_key(bind_key)).is_none());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::ServingBindAddress { value: None }]
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(bind_key)).unwrap()["value"],
        "::, 4 of 4"
    );
}

#[test]
fn open_numeric_tab_gating_key_isolation_and_two_step_escape() {
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Switch to Orchestration: row 0 (`broker.enabled`, Fixed) is selected while `broker.maxDepth`,
    // and `broker.maxConcurrentSubagents` are unselected numeric rows.
    press(&mut rt, &nav_key(SettingGroup::Orchestration));
    assert_eq!(focused(&rt).as_deref(), Some("settings-row-broker.enabled"));

    // Full Tab cycle with FKA both off and on must NEVER visit dormant inputs of unselected Open rows.
    for fka in [false, true] {
        rt.set_full_keyboard_access(fka);
        rt.frame(0.0);
        for expected in [
            SETTINGS_CLOSE_KEY,
            "settings-nav-orchestration",
            "settings-row-broker.enabled",
        ] {
            send_key(&mut rt, Key::Tab, BARE);
            assert_eq!(
                focused(&rt).as_deref(),
                Some(expected),
                "fka={fka}: unselected Open inputs must stay out of Tab order"
            );
        }
    }

    // Pointer-clicking an unselected Open row's numeric input selects its row first and enters Tab order.
    let depth_key = "broker.maxDepth";
    let depth_input = row_numeric_input_key(depth_key);
    let depth_idx = group_rows(SCHEMA, SettingGroup::Orchestration)
        .iter()
        .position(|d| d.key == depth_key)
        .unwrap();
    press(&mut rt, &depth_input);
    assert_eq!(focused(&rt).as_deref(), Some(depth_input.as_str()));
    assert_eq!(
        rt.state.settings.selected_row(SettingGroup::Orchestration),
        depth_idx
    );

    // Focused numeric input isolates typing, arrows, Space, Home, End, bare `i`, and ⌘D from list/disclosure shortcuts.
    send_key(&mut rt, Key::Down, BARE);
    send_key(&mut rt, Key::Up, BARE);
    send_key(&mut rt, Key::Left, BARE);
    send_key(&mut rt, Key::Right, BARE);
    send_key(&mut rt, Key::Home, BARE);
    send_key(&mut rt, Key::End, BARE);
    send_char(&mut rt, ' ', BARE);
    send_char(&mut rt, 'i', BARE);
    send_char(&mut rt, 'd', primary_mods(Platform::Mac));
    assert_eq!(focused(&rt).as_deref(), Some(depth_input.as_str()));
    assert_eq!(
        rt.state.settings.selected_row(SettingGroup::Orchestration),
        depth_idx,
        "arrows/Home/End inside numeric input must not move row selection"
    );
    assert!(
        !rt.state.settings.is_info_expanded(depth_key),
        "bare `i` inside numeric input must not toggle row metadata disclosure"
    );
    assert!(
        setting_mutations(&mut replies).is_empty(),
        "⌘D inside numeric input must not reset the setting"
    );

    // Tab exits the focused numeric input without trapping focus (skipping sibling unselected Open rows).
    let shift = Mods {
        shift: true,
        ..BARE
    };
    send_key(&mut rt, Key::Tab, shift);
    assert_eq!(focused(&rt).as_deref(), Some(row_key(depth_key).as_str()));
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused(&rt).as_deref(), Some(depth_input.as_str()));
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused(&rt).as_deref(), Some(SETTINGS_CLOSE_KEY));

    // 2-step Escape: first Escape reverts/clears draft & returns focus to parent row; second Escape closes Settings.
    rt.update(|window, tx| window.focus_setting_row(depth_idx, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "99");
    send_key(&mut rt, Key::Escape, BARE);
    assert!(rt.state.settings.is_open());
    assert_eq!(focused(&rt).as_deref(), Some(row_key(depth_key).as_str()));
    assert!(rt.state.settings.numeric_draft(depth_key).is_none());
    assert!(setting_mutations(&mut replies).is_empty());

    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.settings.is_open());
}

#[test]
fn debug_scene_settings_experimental_renders_minimum_penalty_with_live_dollar_preview() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-experimental");
    assert!(rt.state.settings.is_open());
    assert_eq!(rt.state.settings.group, SettingGroup::Experimental);
    let penalty_key = "compaction.scheduled.minimumPenalty";
    assert!(find(&rt, &row_numeric_input_key(penalty_key)).is_some());
    assert_eq!(text_of(&rt, &row_numeric_preview_key(penalty_key)), "$2.50");
    assert!(find(&rt, &row_reset_key(penalty_key)).is_some());
}

// ---- #1021: AgentSelection Open Setting (`derivation.errand`) and Setting-mode `ModelPicker` ----

fn agent_selection_test_catalog() -> shaman_protocol::ModelCatalog {
    use shaman_protocol::{
        ApprovalPosture, ClaudePermissionMode, ModelAvailability, ModelCatalog, ModelDescriptor,
        ModelDetails, ModelId, ModelOptionChoice, ModelOptionChoiceId, ModelOptionDescriptor,
        ModelOptionId, ModelOptionKind, ModelOptionRole, ProviderCatalogStatus, ProviderId,
        ProviderKind, ProviderModelCatalog,
    };

    let sonnet = ModelDescriptor {
        id: ModelId::new("claude-sonnet-4-6"),
        provider: ProviderId::new("claude"),
        display_name: "Sonnet 4.6".to_owned(),
        description: "Balanced model".to_owned(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![
            ModelOptionDescriptor {
                id: ModelOptionId::new("mode"),
                label: "Mode".to_owned(),
                description: None,
                role: ModelOptionRole::Mode,
                kind: ModelOptionKind::Toggle { default: false },
            },
            ModelOptionDescriptor {
                id: ModelOptionId::new("reasoning_effort"),
                label: "Reasoning effort".to_owned(),
                description: None,
                role: ModelOptionRole::ReasoningEffort,
                kind: ModelOptionKind::Select {
                    choices: vec![
                        ModelOptionChoice {
                            id: ModelOptionChoiceId::new("low"),
                            label: "Low".to_owned(),
                            description: None,
                            availability: ModelAvailability::Available,
                        },
                        ModelOptionChoice {
                            id: ModelOptionChoiceId::new("medium"),
                            label: "Medium".to_owned(),
                            description: None,
                            availability: ModelAvailability::Available,
                        },
                        ModelOptionChoice {
                            id: ModelOptionChoiceId::new("high"),
                            label: "High".to_owned(),
                            description: None,
                            availability: ModelAvailability::Available,
                        },
                    ],
                    default: ModelOptionChoiceId::new("medium"),
                },
            },
            ModelOptionDescriptor {
                id: ModelOptionId::new("routing_tier"),
                label: "Routing tier".to_owned(),
                description: None,
                role: ModelOptionRole::RoutingTier,
                kind: ModelOptionKind::Select {
                    choices: vec![
                        ModelOptionChoice {
                            id: ModelOptionChoiceId::new("standard"),
                            label: "Standard".to_owned(),
                            description: None,
                            availability: ModelAvailability::Available,
                        },
                        ModelOptionChoice {
                            id: ModelOptionChoiceId::new("hydrafusion"),
                            label: "High".to_owned(),
                            description: None,
                            availability: ModelAvailability::Available,
                        },
                    ],
                    default: ModelOptionChoiceId::new("standard"),
                },
            },
        ],
        details: ModelDetails::default(),
    };
    let haiku = ModelDescriptor {
        id: ModelId::new("claude-haiku-4-5"),
        provider: ProviderId::new("claude"),
        display_name: "Haiku 4.5".to_owned(),
        description: "Fast model".to_owned(),
        is_default: false,
        availability: ModelAvailability::Available,
        options: Vec::new(),
        details: ModelDetails::default(),
    };
    ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("claude"),
            display_name: "Claude".to_owned(),
            models: vec![sonnet, haiku],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            }),
            kind: Some(ProviderKind::Native),
            capabilities: None,
        }],
    }
}

#[test]
fn agent_selection_derivation_errand_renders_segments_strip_fallback_and_picker_round_trip() {
    use shaman_protocol::{
        AgentSelection, DerivationErrand, ModelId, ModelOptionChoiceId, ModelOptionId,
        ModelOptionSelection, ModelOptionValue, ProviderId,
    };

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|w, _| {
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, agent_selection_test_catalog());
    });
    rt.update(|w, tx| w.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let key = shaman_protocol::settings::keys::DERIVATION_ERRAND;
    // Renders `[Session | Off | Model]` with no pinned-model strip at default (`Session`).
    assert_eq!(text_of(&rt, &row_segment_key(key, 0)), "Session");
    assert_eq!(text_of(&rt, &row_segment_key(key, 1)), "Off");
    assert_eq!(text_of(&rt, &row_segment_key(key, 2)), "Model");
    assert!(find(&rt, &row_agent_strip_key(key)).is_none());
    assert!(find(&rt, &row_agent_change_key(key)).is_none());
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "Session"
    );

    // Clicking `Model` opens desktop's shared `ModelPicker` stacked over Settings in Setting mode,
    // without Approval Posture and without user-only Model Options (`mode`, `routing_tier`).
    press(&mut rt, &row_segment_key(key, 2));
    assert!(
        rt.state.settings.is_open(),
        "Settings stays open underneath"
    );
    assert!(rt.state.model.model_picker().is_open());
    assert_eq!(
        rt.state.model.model_picker().purpose(),
        shaman_client_model::model_picker::ModelPickerPurpose::Setting
    );
    assert!(find(&rt, "model-picker-dialog").is_some());
    assert!(
        find(&rt, "model-picker-posture").is_none(),
        "Approval Posture must be completely hidden in Setting mode"
    );
    assert!(
        find(&rt, "model-picker-option-0").is_some(),
        "reasoning_effort option should be shown"
    );
    assert!(
        find(&rt, "model-picker-option-1").is_none(),
        "user-only Mode and RoutingTier options must be stripped"
    );
    let _ = asked(&mut replies);

    // Choose `High` reasoning effort (choice 2 on option 0) and click `Use`.
    press(&mut rt, "model-picker-option-0-2");
    press(&mut rt, "model-picker-use");

    assert!(!rt.state.model.model_picker().is_open());
    assert!(rt.state.settings.is_open());
    let expected_sel = AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-sonnet-4-6"),
        options: vec![ModelOptionSelection {
            id: ModelOptionId::new("reasoning_effort"),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new("high"),
            },
        }],
    };
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(expected_sel.clone())),
        }
    );
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key(key).as_str()),
        "Use must restore focus to derivation.errand row"
    );

    // Compact pinned-model strip shows resolved display name + non-default option summary + `Change…`.
    let strip_text = text_of(&rt, &row_agent_strip_key(key));
    assert!(
        strip_text.contains("Sonnet 4.6 · High"),
        "expected resolved summary in strip, got {strip_text:?}"
    );
    assert_eq!(text_of(&rt, &row_agent_change_key(key)), "Change…");
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "Sonnet 4.6 · High"
    );

    // Confirm the snapshot landing keeps it pinned, then click `Change…` and press `Escape` -> zero mutation & focus restored.
    let mut snap = SettingsSnapshot::default();
    snap.settings.derivation.errand = DerivationErrand::Pinned(expected_sel.clone());
    snap.pinned
        .insert(key.to_owned(), std::path::PathBuf::from("shaman.jsonc"));
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: edits[0].0,
            snapshot: Box::new(snap.clone()),
        }),
    );
    settled(&mut rt);

    press(&mut rt, &row_agent_change_key(key));
    assert!(rt.state.model.model_picker().is_open());
    assert_eq!(
        rt.state
            .model
            .model_picker()
            .focused_model()
            .map(|m| m.id.as_str()),
        Some("claude-sonnet-4-6")
    );
    let _ = asked(&mut replies);
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert!(rt.state.settings.is_open());
    assert!(
        setting_mutations(&mut replies).is_empty(),
        "Escape must make zero mutation"
    );
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));

    // Pressing `Enter` on the focused `derivation.errand` row opens `ModelPicker`, and pressing `Use` without
    // changing the already-pinned selection closes cleanly without sending a redundant mutation.
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.model.model_picker().is_open());
    let _ = asked(&mut replies);
    press(&mut rt, "model-picker-use");
    assert!(!rt.state.model.model_picker().is_open());
    assert!(rt.state.settings.is_open());
    assert!(
        setting_mutations(&mut replies).is_empty(),
        "re-confirming an unchanged already-pinned selection should not emit a redundant mutation"
    );
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));

    // Pressing `Enter` again opens `ModelPicker`, and clicking `Cancel` closes with zero mutation.
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.model.model_picker().is_open());
    let _ = asked(&mut replies);
    press(&mut rt, "model-picker-cancel");
    assert!(!rt.state.model.model_picker().is_open());
    assert!(rt.state.settings.is_open());
    assert!(setting_mutations(&mut replies).is_empty());
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));

    // When a pinned model is absent from the local catalog, strip and a11y value fall back to `provider · model`.
    let mut unknown_snap = SettingsSnapshot::default();
    unknown_snap.settings.derivation.errand = DerivationErrand::Pinned(AgentSelection {
        provider: ProviderId::new("acme"),
        model: ModelId::new("ghost-model"),
        options: Vec::new(),
    });
    unknown_snap
        .pinned
        .insert(key.to_owned(), std::path::PathBuf::from("shaman.jsonc"));
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(unknown_snap)),
    );
    assert!(
        text_of(&rt, &row_agent_strip_key(key)).contains("acme · ghost-model"),
        "unresolved model must fall back to provider · model"
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "acme · ghost-model"
    );

    // ⌘D resets to built-in default (`Session`), removing the pinned strip.
    send_char(&mut rt, 'd', primary_mods(Platform::Mac));
    let reset_edits = setting_mutations(&mut replies);
    assert_eq!(reset_edits.len(), 1);
    assert_eq!(
        reset_edits[0].1,
        SettingMutation::DerivationErrand { value: None }
    );
    assert!(find(&rt, &row_agent_strip_key(key)).is_none());
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "Session"
    );
}

#[test]
fn agent_selection_arrows_space_and_change_button_tab_gating() {
    use shaman_protocol::{AgentSelection, DerivationErrand, ModelId, ProviderId};

    let (mut rt, mut replies) = attached_window(Platform::Windows);
    rt.update(|w, _| {
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, agent_selection_test_catalog());
    });
    let key = shaman_protocol::settings::keys::DERIVATION_ERRAND;
    let pinned_sel = AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-haiku-4-5"),
        options: Vec::new(),
    };
    let mut snap = SettingsSnapshot::default();
    snap.settings.derivation.errand = DerivationErrand::Pinned(pinned_sel);
    snap.pinned
        .insert(key.to_owned(), std::path::PathBuf::from("shaman.jsonc"));
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snap)));

    rt.update(|w, tx| w.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Row 0 (`updates.mode`) is selected; `derivation.errand` is unselected -> `Change…` must NOT be in Tab order.
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_key("updates.mode").as_str())
    );
    let mut visited = Vec::new();
    for _ in 0..5 {
        send_key(&mut rt, Key::Tab, BARE);
        visited.push(focused(&rt).unwrap_or_default());
    }
    assert!(
        visited.iter().all(|k| k != &row_agent_change_key(key)),
        "Change… must stay out of Tab order when derivation.errand is unselected, visited: {visited:?}"
    );

    // Clicking `Change…` while `derivation.errand` is unselected selects the row first and opens ModelPicker;
    // Escape returns focus to `derivation.errand`.
    press(&mut rt, &row_agent_change_key(key));
    assert_eq!(rt.state.settings.selected_row(SettingGroup::General), 1);
    assert!(rt.state.model.model_picker().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));
    let _ = asked(&mut replies);

    // With `derivation.errand` selected (row 1): Tab reaches `Change…` and Enter on `Change…` opens ModelPicker.
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(row_agent_change_key(key).as_str()),
        "Change… must be focusable in Tab order when derivation.errand is selected"
    );
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.model.model_picker().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));
    let _ = asked(&mut replies);

    // From pinned Model: `→` is a no-op (never opens a modal).
    send_key(&mut rt, Key::Right, BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert!(setting_mutations(&mut replies).is_empty());

    // From pinned Model: `←` steps to `Off` (last named choice) without opening a modal.
    send_key(&mut rt, Key::Left, BARE);
    assert!(!rt.state.model.model_picker().is_open());
    let edits = setting_mutations(&mut replies);
    assert_eq!(
        edits.into_iter().map(|(_, m)| m).collect::<Vec<_>>(),
        vec![SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Off),
        }]
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "Off"
    );

    // From `Off`: `→` stops at `Off` and never opens `ModelPicker`.
    send_key(&mut rt, Key::Right, BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert!(setting_mutations(&mut replies).is_empty());

    // From `Off`: `Space` wraps to `Session` (never opens `ModelPicker`); `Space` again moves to `Off`.
    send_char(&mut rt, ' ', BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::FollowSession),
        }]
    );
    send_char(&mut rt, ' ', BARE);
    assert!(!rt.state.model.model_picker().is_open());
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Off),
        }]
    );

    // From `Off`: `←` steps to `Session`; `←` again is a no-op.
    send_key(&mut rt, Key::Left, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::FollowSession),
        }]
    );
    send_key(&mut rt, Key::Left, BARE);
    assert!(setting_mutations(&mut replies).is_empty());

    // Ctrl+D on Windows resets the pin.
    send_char(&mut rt, 'd', primary_mods(Platform::Windows));
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::DerivationErrand { value: None }]
    );
}

#[test]
fn agent_selection_setting_picker_targets_local_while_active_landing_is_remote() {
    use shaman_protocol::{
        DerivationErrand, ModelAvailability, ModelCatalog, ModelDescriptor, ModelDetails, ModelId,
        ProviderCatalogStatus, ProviderId, ProviderKind, ProviderModelCatalog,
    };

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let remote = Origin::Remote("studio".to_owned());
    let remote_catalog = ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("claude"),
            display_name: "Claude".to_owned(),
            models: vec![ModelDescriptor {
                id: ModelId::new("studio-only"),
                provider: ProviderId::new("claude"),
                display_name: "Studio Only".to_owned(),
                description: String::new(),
                is_default: true,
                availability: ModelAvailability::Available,
                options: Vec::new(),
                details: ModelDetails::default(),
            }],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: Some(ProviderKind::Native),
            capabilities: None,
        }],
    };
    rt.update(|w, _| {
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, agent_selection_test_catalog());
        fixtures::landing_moved(w, remote.clone());
        w.model
            .model_picker_mut()
            .adopt_catalog(remote.clone(), remote_catalog);
    });
    rt.frame(0.0);
    assert_eq!(*rt.state.model.landing_origin(), remote);

    rt.update(|w, tx| w.open_settings(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let key = shaman_protocol::settings::keys::DERIVATION_ERRAND;
    press(&mut rt, &row_segment_key(key, 2));
    assert!(rt.state.model.model_picker().is_open());
    assert_eq!(
        *rt.state.model.landing_origin(),
        remote,
        "opening Setting-mode ModelPicker must not overwrite the Client's landing on a remote"
    );
    assert!(
        find(&rt, "model-picker-origin").is_none(),
        "Setting-mode ModelPicker browses Local and must not show Remote landing label"
    );
    assert!(
        find(&rt, "model-picker-model-claude-claude-sonnet-4-6").is_some(),
        "Local models must be listed"
    );
    assert!(
        find(&rt, "model-picker-model-claude-studio-only").is_none(),
        "Remote-only models must not be listed in Setting mode"
    );

    let list_origin = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListModels(req)) => Some(req.origin().clone()),
            _ => None,
        })
        .expect("expected ListModels ask");
    assert_eq!(list_origin, Origin::Local);

    // Choose Local `Haiku 4.5` and click `Use` -> commits pin, restores focus, the Landing on a Remote untouched.
    press(&mut rt, "model-picker-model-claude-claude-haiku-4-5");
    press(&mut rt, "model-picker-use");
    assert!(!rt.state.model.model_picker().is_open());
    assert!(rt.state.settings.is_open());
    assert_eq!(*rt.state.model.landing_origin(), remote);
    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(shaman_protocol::AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("claude-haiku-4-5"),
                options: Vec::new(),
            })),
        }
    );
    assert!(
        text_of(&rt, &row_agent_strip_key(key)).contains("Haiku 4.5"),
        "pinned-model strip must resolve against Origin::Local while Landing's Origin is Remote"
    );
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));
}

static SYNTHETIC_AGENT_SELECTION_SCHEMA: &[SettingDescriptor] = &[SettingDescriptor {
    key: "test.helperAgent",
    label: "Helper agent",
    description: "Synthetic novel AgentSelection setting",
    group: SettingGroup::General,
    scope: SettingScope::Server,
    sidekick: SidekickAccess::ReadAndChange,
    values: SettingValues::Open {
        named: &[
            SettingChoice {
                value: "auto",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::DerivationErrand {
                    value: Some(shaman_protocol::DerivationErrand::FollowSession),
                },
            },
            SettingChoice {
                value: "disabled",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::DerivationErrand {
                    value: Some(shaman_protocol::DerivationErrand::Off),
                },
            },
        ],
        accepts: "an agent selection",
        spell: |settings| match &settings.derivation.errand {
            shaman_protocol::DerivationErrand::Pinned(sel) => {
                format!("{} · {}", sel.provider, sel.model)
            }
            shaman_protocol::DerivationErrand::FollowSession => "auto".to_owned(),
            shaman_protocol::DerivationErrand::Off => "disabled".to_owned(),
        },
        chosen_at: Some(SettingChoiceSurface::AgentSelection {
            current: |settings| match &settings.derivation.errand {
                shaman_protocol::DerivationErrand::Pinned(sel) => Some(sel.clone()),
                _ => None,
            },
            pin: |sel| SettingMutation::DerivationErrand {
                value: Some(shaman_protocol::DerivationErrand::Pinned(sel)),
            },
        }),
    },
    reset: SettingMutation::DerivationErrand { value: None },
}];

#[test]
fn synthetic_novel_agent_selection_descriptor_renders_and_edits_with_zero_special_casing() {
    use shaman_protocol::{AgentSelection, DerivationErrand, ModelId, ProviderId};

    let (mut rt, mut replies) = attached_window(Platform::Linux);
    rt.update(|w, tx| {
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, agent_selection_test_catalog());
        w.settings.set_schema(SYNTHETIC_AGENT_SELECTION_SCHEMA);
        w.open_settings(tx);
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let key = "test.helperAgent";
    assert_eq!(text_of(&rt, &row_segment_key(key, 0)), "Auto");
    assert_eq!(text_of(&rt, &row_segment_key(key, 1)), "Disabled");
    assert_eq!(text_of(&rt, &row_segment_key(key, 2)), "Model");
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "Auto"
    );

    // Enter opens Setting-mode ModelPicker without posture; Use pins the chosen model.
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.model.model_picker().is_open());
    assert!(find(&rt, "model-picker-posture").is_none());
    let _ = asked(&mut replies);
    press(&mut rt, "model-picker-model-claude-claude-haiku-4-5");
    press(&mut rt, "model-picker-use");

    let edits = setting_mutations(&mut replies);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].1,
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("claude-haiku-4-5"),
                options: Vec::new(),
            })),
        }
    );
    assert!(text_of(&rt, &row_agent_strip_key(key)).contains("Haiku 4.5"));
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));

    // `←` from pinned Model steps to the last named choice (`Disabled`).
    send_key(&mut rt, Key::Left, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Off),
        }]
    );
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(key)).unwrap()["value"],
        "Disabled"
    );
}

// ---- #1022: Combined Orchestration scene, 40-setting completeness, and Open+diagnostics+info responsive sweep ----

#[test]
fn broker_and_remote_scenes_show_their_own_pinned_values() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-orchestration");
    settled(&mut rt);

    assert_eq!(rt.state.settings.group, SettingGroup::Orchestration);
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::Orchestration)),
        "Orchestration"
    );

    let list_r = rect(&rt, SETTINGS_LIST_KEY);

    // The broker input belongs only to Orchestration.
    let depth_key = shaman_protocol::settings::keys::BROKER_MAX_DEPTH;
    let port_key = shaman_protocol::settings::keys::SERVING_PORT;
    let bind_key = shaman_protocol::settings::keys::SERVING_BIND_ADDRESS;
    let relays_key = shaman_protocol::settings::keys::SERVING_RELAYS;

    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(depth_key)).unwrap()["value"],
        "6"
    );
    assert!(find(&rt, &row_numeric_input_key(depth_key)).is_some());
    assert!(find(&rt, &row_dot_key(depth_key)).is_some());
    assert!(find(&rt, &row_reset_key(depth_key)).is_some());
    assert!(find(&rt, &row_key(port_key)).is_none());
    crate::testing::pose(&mut rt, "settings-remote-access");
    assert!(find(&rt, &row_key(depth_key)).is_none());
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::RemoteAccess)),
        "Remote access · This machine · Desk"
    );

    assert!(find(&rt, &row_numeric_input_key(port_key)).is_some());
    assert_eq!(
        a11y_node(&rt.accessibility_json(), &row_key(port_key)).unwrap()["value"],
        "8443"
    );

    assert_eq!(
        text_of(&rt, &row_custom_badge_key(bind_key)),
        "192.168.1.5 · from config"
    );

    assert!(text_of(&rt, &row_list_entry_key(relays_key, 0)).contains("https://relay.shaman.test"));
    assert!(find(&rt, &row_list_input_key(relays_key)).is_some());
    assert!(find(&rt, &row_list_browse_key(relays_key)).is_none());

    for (name, key) in [
        ("serving.port", row_key(port_key)),
        ("serving.bindAddress", row_key(bind_key)),
        ("serving.relays", row_key(relays_key)),
        ("serving.relays entry", row_list_entry_key(relays_key, 0)),
        ("serving.relays input", row_list_input_key(relays_key)),
    ] {
        rt.update(|w, _| w.settings.preview_scroll_bottom = false);
        scroll_list_to(&mut rt, &key);
        let r = rect(&rt, &key);
        assert!(
            r.y >= list_r.y - 0.5 && r.bottom() <= list_r.bottom() + 0.5,
            "{name} ({r:?}) must fit unclipped inside settings-list ({list_r:?})"
        );
    }
}

#[test]
fn all_in_scope_schema_settings_render_across_all_nine_groups_with_no_duplicates_or_tui_only() {
    use shaman_protocol::{ClientKind, ProviderId, settings::keys};

    let expected_in_scope: std::collections::BTreeSet<&'static str> = SCHEMA
        .iter()
        .filter(|d| lists_setting(d))
        .map(|d| d.key)
        .collect();
    let expected_unlisted: std::collections::BTreeSet<&'static str> = SCHEMA
        .iter()
        .filter(|d| d.scope.offered_to(ClientKind::Desktop) && !lists_setting(d))
        .map(|d| d.key)
        .collect();
    let expected_tui_only: std::collections::BTreeSet<&'static str> = SCHEMA
        .iter()
        .filter(|d| !d.scope.offered_to(ClientKind::Desktop))
        .map(|d| d.key)
        .collect();
    assert_eq!(expected_in_scope.len(), 54);
    assert_eq!(
        expected_unlisted,
        std::collections::BTreeSet::from([keys::FORGE_HOSTS])
    );
    assert_eq!(expected_tui_only.len(), 8);

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| {
        window
            .settings
            .providers
            .pose(fixtures::provider_inventory(), Some("codex"));
        window.open_settings(tx);
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    let mut seen_across_groups: std::collections::BTreeSet<&'static str> =
        std::collections::BTreeSet::new();
    let mut updates_mode_total_rows = 0usize;

    for &group in &PANEL_GROUPS {
        press(&mut rt, &nav_key(group));
        settled(&mut rt);

        if group == SettingGroup::Providers {
            for provider_name in ["codex", "copilot", "claude"] {
                let provider_id = ProviderId::new(provider_name);
                press(&mut rt, &providers::row_key(&provider_id));
                settled(&mut rt);

                // Verify enablement Setting renders via subdued key + info button.
                let enable_key_text = text_of(&rt, &providers::enable_key_el(&provider_id));
                let enable_descriptor = SCHEMA
                    .iter()
                    .find(|d| d.key == enable_key_text)
                    .unwrap_or_else(|| {
                        panic!("enablement key {enable_key_text:?} not found in SCHEMA")
                    });
                assert!(
                    find(&rt, &row_info_key(enable_descriptor.key)).is_some(),
                    "missing info toggle for {}",
                    enable_descriptor.key
                );
                assert!(
                    seen_across_groups.insert(enable_descriptor.key),
                    "duplicate setting {}",
                    enable_descriptor.key
                );

                // Verify posture Settings and non-posture `other_settings` for this provider.
                let prefix = format!("provider.{provider_name}.");
                let other_provider_settings =
                    shaman_client_model::provider_management::other_provider_settings_in(
                        SCHEMA,
                        &provider_id,
                    );
                for descriptor in SCHEMA.iter().filter(|d| {
                    d.group == SettingGroup::Providers
                        && d.scope.offered_to(ClientKind::Desktop)
                        && d.key.starts_with(&prefix)
                        && d.key != enable_descriptor.key
                }) {
                    assert!(
                        find(&rt, &row_info_key(descriptor.key)).is_some(),
                        "missing provider setting {} in {provider_name}",
                        descriptor.key
                    );
                    if other_provider_settings
                        .iter()
                        .any(|other| other.key == descriptor.key)
                    {
                        assert!(
                            find(&rt, &row_key(descriptor.key)).is_some(),
                            "non-posture provider setting {} must render through setting_row",
                            descriptor.key
                        );
                    }
                    assert!(
                        seen_across_groups.insert(descriptor.key),
                        "duplicate setting {}",
                        descriptor.key
                    );
                }

                // Zero TUI-only keys appear anywhere in Providers.
                for tui_key in &expected_tui_only {
                    assert!(
                        find(&rt, &row_key(tui_key)).is_none()
                            && find(&rt, &row_info_key(tui_key)).is_none(),
                        "TUI-only setting {tui_key} must not appear in Providers ({provider_name})"
                    );
                }
            }
            continue;
        }

        // Non-Providers group: inspect every rendered `settings-row-*` in the element tree.
        let rendered_row_keys: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.key)
            .filter(|k| k.starts_with(ROW_KEY_PREFIX))
            .collect();
        let expected_rows = group_rows(SCHEMA, group);
        assert_eq!(
            rendered_row_keys.len(),
            expected_rows.len(),
            "group {group:?} rendered duplicate or unexpected rows: {rendered_row_keys:?}"
        );
        if group == SettingGroup::General {
            assert_eq!(
                rendered_row_keys.first().map(String::as_str),
                Some(row_key(keys::UPDATES_MODE).as_str()),
                "updates.mode must be row 0 of General"
            );
        }
        let updates_count_here = rendered_row_keys
            .iter()
            .filter(|k| k.as_str() == row_key(keys::UPDATES_MODE))
            .count();
        updates_mode_total_rows += updates_count_here;

        for descriptor in expected_rows {
            assert!(
                find(&rt, &row_key(descriptor.key)).is_some(),
                "missing row {} in {group:?}",
                descriptor.key
            );
            assert!(
                find(&rt, &row_info_key(descriptor.key)).is_some(),
                "missing info toggle for {} in {group:?}",
                descriptor.key
            );
            assert!(
                seen_across_groups.insert(descriptor.key),
                "duplicate setting {} across groups",
                descriptor.key
            );
        }

        for tui_key in &expected_tui_only {
            assert!(
                find(&rt, &row_key(tui_key)).is_none()
                    && find(&rt, &row_info_key(tui_key)).is_none(),
                "TUI-only setting {tui_key} must not appear in {group:?}"
            );
        }
    }

    assert_eq!(
        updates_mode_total_rows, 1,
        "updates.mode must render exactly once across all 9 groups"
    );
    assert_eq!(
        seen_across_groups, expected_in_scope,
        "rendered desktop settings must match all 40 in-scope SCHEMA settings"
    );
}

#[test]
fn open_control_families_compose_with_inline_diagnostics_and_info_disclosures_across_responsive_widths()
 {
    use shaman_protocol::{
        AgentSelection, AutoReclaim, DerivationErrand, ModelId, PenaltyThreshold, ProviderId,
        SettingsDiagnostic, SettingsDiagnosticSeverity, settings::keys,
    };

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let config_file = test_config_file("shaman.jsonc");
    let custom_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5));

    let open_cases: &[(SettingGroup, &'static str, SettingsDiagnosticSeverity, &str)] = &[
        (
            SettingGroup::General,
            keys::DERIVATION_ERRAND,
            SettingsDiagnosticSeverity::Warning,
            "ignored unknown derivation errand option",
        ),
        (
            SettingGroup::SourceControl,
            keys::WORKTREE_AUTO_RECLAIM,
            SettingsDiagnosticSeverity::AtNextStart,
            "changed outside Shaman; takes effect at the next start",
        ),
        (
            SettingGroup::SourceControl,
            keys::WORKSPACE_ROOTS,
            SettingsDiagnosticSeverity::Warning,
            "ignored duplicate workspace root entry",
        ),
        (
            SettingGroup::Orchestration,
            keys::BROKER_MAX_DEPTH,
            SettingsDiagnosticSeverity::AtNextStart,
            "changed outside Shaman; takes effect at the next start",
        ),
        (
            SettingGroup::RemoteAccess,
            keys::SERVING_BIND_ADDRESS,
            SettingsDiagnosticSeverity::Warning,
            "ignored invalid fallback address",
        ),
        (
            SettingGroup::RemoteAccess,
            keys::SERVING_RELAYS,
            SettingsDiagnosticSeverity::AtNextStart,
            "changed outside Shaman; takes effect at the next start",
        ),
        (
            SettingGroup::RemoteAccess,
            keys::SERVING_HOSTNAMES,
            SettingsDiagnosticSeverity::AtNextStart,
            "changed outside Shaman; takes effect at the next start",
        ),
        (
            SettingGroup::Experimental,
            keys::COMPACTION_SCHEDULED_MINIMUM_PENALTY,
            SettingsDiagnosticSeverity::Warning,
            "ignored negative penalty override",
        ),
    ];

    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.derivation.errand = DerivationErrand::Pinned(AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("claude-haiku-4-5"),
        options: Vec::new(),
    });
    snapshot.settings.worktree.auto_reclaim = AutoReclaim::AfterDays(14);
    snapshot.settings.workspace.roots = vec!["~/Projects".to_owned()];
    snapshot.settings.broker.max_depth = 6;
    snapshot.settings.serving.bind_address = custom_ip;
    snapshot.settings.serving.relays = vec!["https://relay.shaman.test".to_owned()];
    snapshot.settings.serving.hostnames = vec!["workstation.home.arpa".to_owned()];
    snapshot.settings.compaction.scheduled.minimum_penalty =
        PenaltyThreshold::from_cents(250).expect("250 cents is valid");

    for &(_, key, severity, message) in open_cases {
        snapshot.pinned.insert(key.to_owned(), config_file.clone());
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity,
            file: config_file.clone(),
            key: Some(key.to_owned()),
            message: message.to_owned(),
        });
    }

    rt.update(|w, _| {
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, agent_selection_test_catalog());
    });
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snapshot)));
    rt.update(|w, tx| {
        w.open_settings(tx);
        for &(_, key, _, _) in open_cases {
            w.settings.expand_info(key);
        }
    });
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Viewport widths corresponding to sheet widths 960 (capped to 920), 820, 700, 600, 520 pt.
    let widths = [
        (1008.0_f32, 920.0_f32, false),
        (868.0_f32, 820.0_f32, false),
        (748.0_f32, 700.0_f32, false),
        (648.0_f32, 600.0_f32, false),
        (568.0_f32, 520.0_f32, true),
    ];

    for (viewport_w, expected_sheet_w, expect_stacked) in widths {
        rt.set_viewport((viewport_w, 800.0), 2.0);
        rt.frame(0.0);
        rt.frame(0.0);

        let sheet = rect(&rt, SETTINGS_SHEET_KEY);
        assert!(
            (sheet.w - expected_sheet_w).abs() < 0.5,
            "viewport {viewport_w}: expected sheet width {expected_sheet_w}, got {}",
            sheet.w
        );

        for &(group, key, _, message) in open_cases {
            if rt.state.settings.group != group {
                rt.update(move |w, tx| w.show_settings_group(group, false, tx));
                settled(&mut rt);
            }
            scroll_list_to(&mut rt, &row_key(key));

            let row_r = rect(&rt, &row_key(key));
            let ctrl_r = rect(&rt, &row_control_key(key));
            let diag_r = rect(&rt, &row_diagnostic_key(key, 0));
            let disc_r = rect(&rt, &row_disclosure_key(key));
            let copy_r = rect(&rt, &row_copy_key(key));

            // Positive dimensions on every composed piece.
            assert!(
                ctrl_r.w > 0.0 && ctrl_r.h > 0.0,
                "{key} @ {expected_sheet_w}pt: empty control rect {ctrl_r:?}"
            );
            assert!(
                diag_r.w > 0.0 && diag_r.h > 0.0,
                "{key} @ {expected_sheet_w}pt: empty diagnostic rect {diag_r:?}"
            );
            assert!(
                disc_r.w > 0.0 && disc_r.h > 0.0,
                "{key} @ {expected_sheet_w}pt: empty disclosure rect {disc_r:?}"
            );
            assert!(
                copy_r.w > 0.0 && copy_r.h > 0.0,
                "{key} @ {expected_sheet_w}pt: empty copy button rect {copy_r:?}"
            );

            // Control-family-specific sub-elements remain visible alongside diagnostics and disclosure.
            match key {
                keys::DERIVATION_ERRAND => {
                    let strip_r = rect(&rt, &row_agent_strip_key(key));
                    assert!(
                        diag_r.y >= strip_r.bottom() - 0.5,
                        "{key} @ {expected_sheet_w}pt: diagnostic overlaps agent strip ({strip_r:?} vs {diag_r:?})"
                    );
                }
                keys::WORKTREE_AUTO_RECLAIM | keys::BROKER_MAX_DEPTH => {
                    assert!(find(&rt, &row_numeric_input_key(key)).is_some());
                }
                keys::COMPACTION_SCHEDULED_MINIMUM_PENALTY => {
                    assert!(find(&rt, &row_numeric_input_key(key)).is_some());
                    assert_eq!(text_of(&rt, &row_numeric_preview_key(key)), "$2.50");
                }
                keys::SERVING_BIND_ADDRESS => {
                    assert_eq!(
                        text_of(&rt, &row_custom_badge_key(key)),
                        "192.168.1.5 · from config"
                    );
                }
                keys::WORKSPACE_ROOTS => {
                    assert!(find(&rt, &row_list_entry_key(key, 0)).is_some());
                    assert!(find(&rt, &row_list_browse_key(key)).is_some());
                }
                keys::SERVING_RELAYS | keys::SERVING_HOSTNAMES => {
                    assert!(find(&rt, &row_list_entry_key(key, 0)).is_some());
                    assert!(find(&rt, &row_list_browse_key(key)).is_none());
                }
                _ => {}
            }

            // Strict vertical composition order: control -> diagnostic -> disclosure, zero overlap.
            assert!(
                diag_r.y >= ctrl_r.bottom() - 0.5,
                "{key} @ {expected_sheet_w}pt: diagnostic {diag_r:?} overlaps control {ctrl_r:?}"
            );
            assert!(
                disc_r.y >= diag_r.bottom() - 0.5,
                "{key} @ {expected_sheet_w}pt: disclosure {disc_r:?} overlaps diagnostic {diag_r:?}"
            );

            // Horizontal containment within the row bounds (no overflow at narrow widths).
            for (name, r) in [
                ("control", ctrl_r),
                ("diagnostic", diag_r),
                ("disclosure", disc_r),
                ("copy", copy_r),
            ] {
                assert!(
                    r.x >= row_r.x - 0.5 && r.right() <= row_r.right() + 0.5,
                    "{key} @ {expected_sheet_w}pt: {name} {r:?} overflows row {row_r:?}"
                );
            }

            // Stacked layout check for non-TextList Open rows at 520pt.
            if key != keys::WORKSPACE_ROOTS
                && key != keys::SERVING_RELAYS
                && key != keys::SERVING_HOSTNAMES
            {
                let label_r = rect(&rt, &row_label_key(key));
                let desc_r = rect(&rt, &row_description_key(key));
                if expect_stacked {
                    assert!(
                        ctrl_r.y >= desc_r.bottom() - 0.5,
                        "{key} @ {expected_sheet_w}pt: control {ctrl_r:?} should stack beneath description {desc_r:?}"
                    );
                } else {
                    assert!(
                        ctrl_r.x >= label_r.right() - 0.5,
                        "{key} @ {expected_sheet_w}pt: control {ctrl_r:?} should sit beside label {label_r:?}"
                    );
                }
            }

            // Text & a11y composition remain intact at every width.
            assert!(text_of(&rt, &row_diagnostic_key(key, 0)).contains(message));
            assert!(text_of(&rt, &row_disclosure_key(key)).contains(key));
            let tree = rt.accessibility_json();
            let node = a11y_node(&tree, &row_key(key)).expect("open row a11y node");
            assert!(
                a11y_states(node).contains(&"expanded"),
                "{key} @ {expected_sheet_w}pt: a11y node missing expanded state"
            );
            let desc = node["description"].as_str().unwrap_or("");
            assert!(
                desc.contains(message) && desc.contains("details expanded"),
                "{key} @ {expected_sheet_w}pt: a11y description missing diagnostic/expanded: {desc:?}"
            );
        }
    }
}

// ---- #1097: multi-line text Open Settings ----

/// The writing instructions stand beneath the writing style whichever is in force, and say quietly where they have no
/// effect. What is written there is a draft until it is saved, counted as it is typed, kept where a save fails, and
/// given up with `Esc`.
#[test]
fn remote_access_edits_the_local_description_as_one_line_and_resets_its_pin() {
    use super::text_setting::{row_text_counter_key, row_text_input_key};
    let key = shaman_protocol::settings::keys::SERVER_DESCRIPTION;
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    press(&mut rt, GEAR_BUTTON_KEY);
    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    let index = group_rows(SCHEMA, SettingGroup::RemoteAccess)
        .iter()
        .position(|d| d.key == key)
        .unwrap();
    rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(focused(&rt), Some(row_text_input_key(key)));
    send_text(&mut rt, "Desk  upstairs");
    assert_eq!(text_of(&rt, &row_text_counter_key(key)), "13 / 300");
    send_key(&mut rt, Key::Enter, BARE);
    let changes = setting_mutations(&mut replies);
    assert_eq!(changes.len(), 1);
    assert_eq!(
        changes[0].1,
        SettingMutation::ServerDescription {
            value: Some("Desk upstairs".into())
        }
    );
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.server.description = "Desk upstairs".into();
    snapshot.pinned.insert(key.into(), "shaman.jsonc".into());
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: changes[0].0,
            snapshot: Box::new(snapshot),
        }),
    );
    assert_eq!(
        text_of(&rt, &group_key(SettingGroup::RemoteAccess)),
        "Remote access · This machine · Desk upstairs"
    );
    scroll_list_to(&mut rt, &row_reset_key(key));
    press(&mut rt, &row_reset_key(key));
    assert!(matches!(
        setting_mutations(&mut replies).as_slice(),
        [(_, SettingMutation::ServerDescription { value: None })]
    ));
}

#[test]
fn writing_instructions_are_always_shown_counted_saved_kept_on_failure_and_reset() {
    use super::text_setting::{
        row_text_counter_key, row_text_input_key, row_text_note_key, row_text_save_key,
    };
    use shaman_protocol::WritingStyle;

    let key = shaman_protocol::settings::keys::SOURCE_CONTROL_WRITING_STYLE_INSTRUCTIONS;
    let pins = |text: &str| SettingMutation::SourceControlWritingStyleInstructions {
        value: Some(text.to_owned()),
    };
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    press(&mut rt, &nav_key(SettingGroup::SourceControl));
    let _ = asked(&mut replies);
    let rows = group_rows(SCHEMA, SettingGroup::SourceControl);
    let index = rows
        .iter()
        .position(|d| d.key == key)
        .expect("it is listed");
    assert_eq!(
        rows[index - 1].key,
        shaman_protocol::settings::keys::SOURCE_CONTROL_WRITING_STYLE
    );
    scroll_list_to(&mut rt, &row_text_save_key(key));

    assert_eq!(text_of(&rt, &row_text_counter_key(key)), "0 / 2,000");
    assert_eq!(
        text_of(&rt, &row_text_note_key(key)),
        "Applies when writing style is Custom instructions"
    );
    assert!(find(&rt, &row_reset_key(key)).is_none());

    // Return on the row puts the keys in the field, where it breaks a line.
    rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(focused(&rt), Some(row_text_input_key(key)));
    press(&mut rt, &row_text_save_key(key));
    assert!(
        setting_mutations(&mut replies).is_empty(),
        "there is nothing to save yet"
    );
    rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "Be brief.");
    send_key(&mut rt, Key::Enter, BARE);
    send_text(&mut rt, "No emoji.");
    assert_eq!(text_of(&rt, &row_text_counter_key(key)), "19 / 2,000");
    assert!(setting_mutations(&mut replies).is_empty());

    // A save the Server does not answer leaves what was written to save again.
    press(&mut rt, &row_text_save_key(key));
    let [(failed, pinned)] = &setting_mutations(&mut replies)[..] else {
        panic!("one save");
    };
    assert_eq!(*pinned, pins("Be brief.\nNo emoji."));
    let failed = *failed;
    rt.update(move |w, tx| w.handle_setting_mutation_failed(tx, failed));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, &row_error_key(key)), SAVE_FAILED_MESSAGE);
    assert_eq!(
        rt.state.settings.text_draft(key).map(|draft| &*draft.text),
        Some("Be brief.\nNo emoji.")
    );
    press(&mut rt, &row_text_save_key(key));
    let [(saved, _)] = &setting_mutations(&mut replies)[..] else {
        panic!("one more save");
    };

    // Under its own style it has effect, and says nothing.
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.source_control.writing_style = WritingStyle::CustomInstructions;
    snapshot.settings.source_control.writing_style_instructions = "Be brief.\nNo emoji.".into();
    snapshot
        .pinned
        .insert(key.to_owned(), std::path::PathBuf::from("shaman.jsonc"));
    land(
        &mut rt,
        handed(RuntimeEvent::SettingMutated {
            request_id: *saved,
            snapshot: Box::new(snapshot),
        }),
    );
    assert!(find(&rt, &row_text_note_key(key)).is_none());
    assert!(find(&rt, &row_error_key(key)).is_none());
    assert!(
        find(&rt, &row_dot_key(key)).is_some(),
        "it is marked pinned"
    );

    // Too long to save, it says so as it is written, and is not cut.
    rt.update(move |w, _| sync_edit(w.settings.text_draft_mut(key, ""), &"x".repeat(2_001)));
    rt.frame(0.0);
    assert_eq!(text_of(&rt, &row_text_counter_key(key)), "2,001 / 2,000");
    press(&mut rt, &row_text_save_key(key));
    assert!(setting_mutations(&mut replies).is_empty());

    // Esc gives the draft up and hands the keys back to the row, the sheet still open.
    rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
    rt.frame(0.0);
    send_key(&mut rt, Key::Enter, BARE);
    send_key(&mut rt, Key::Escape, BARE);
    assert_eq!(focused(&rt), Some(row_key(key)));
    assert!(rt.state.settings.is_open());
    assert_eq!(text_of(&rt, &row_text_counter_key(key)), "19 / 2,000");

    press(&mut rt, &row_reset_key(key));
    let [(_, reset)] = &setting_mutations(&mut replies)[..] else {
        panic!("one reset");
    };
    assert_eq!(
        *reset,
        SettingMutation::SourceControlWritingStyleInstructions { value: None }
    );
    assert_eq!(text_of(&rt, &row_text_counter_key(key)), "0 / 2,000");
}

/// The platform's primary modifier with Return saves from within the field.
#[test]
fn writing_instructions_are_saved_from_the_field() {
    let key = shaman_protocol::settings::keys::SOURCE_CONTROL_WRITING_STYLE_INSTRUCTIONS;
    for (platform, mods) in [
        (Platform::Mac, Mods { cmd: true, ..BARE }),
        (Platform::Windows, Mods { ctrl: true, ..BARE }),
    ] {
        let (mut rt, mut replies) = attached_window(platform);
        rt.update(|window, tx| window.open_settings(tx));
        rt.frame(0.0);
        press(&mut rt, &nav_key(SettingGroup::SourceControl));
        let _ = asked(&mut replies);
        let index = group_rows(SCHEMA, SettingGroup::SourceControl)
            .iter()
            .position(|d| d.key == key)
            .unwrap();
        rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
        rt.frame(0.0);
        send_key(&mut rt, Key::Enter, BARE);
        send_text(&mut rt, "Rhyme");
        send_key(&mut rt, Key::Enter, mods);
        let saved = setting_mutations(&mut replies);
        assert_eq!(saved.len(), 1, "{platform:?}");
        assert_eq!(
            saved[0].1,
            SettingMutation::SourceControlWritingStyleInstructions {
                value: Some("Rhyme".into())
            }
        );
    }
}

// ---- #1176: serving.hostnames, serving.discovery, passive status & Check connectivity ----

#[test]
fn serving_hostnames_and_discovery_settings_validate_and_mutate() {
    use shaman_protocol::settings::keys;

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    let _ = asked(&mut replies);

    // Toggle `serving.discovery` (defaults to true -> switching off pins false).
    scroll_list_to(&mut rt, &row_key(keys::SERVING_DISCOVERY));
    press(&mut rt, &row_control_key(keys::SERVING_DISCOVERY));
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    assert_eq!(
        mutations[0].1,
        SettingMutation::ServingDiscovery { value: Some(false) }
    );

    // Reject IP literal / disguised IP in `serving.hostnames` with inline error.
    scroll_list_to(&mut rt, &row_key(keys::SERVING_HOSTNAMES));
    let add_key = row_list_add_key(keys::SERVING_HOSTNAMES);
    rt.update(|w, _| {
        sync_edit(
            w.settings.list_input_mut(keys::SERVING_HOSTNAMES),
            "192.168.1.10",
        );
    });
    rt.frame(0.0);
    scroll_list_to(&mut rt, &add_key);
    press(&mut rt, &add_key);
    assert!(setting_mutations(&mut replies).is_empty());
    assert!(
        find(&rt, &row_error_key(keys::SERVING_HOSTNAMES)).is_some(),
        "IP literal in serving.hostnames must show inline validation error"
    );

    // Valid hostname is accepted and emits SettingMutation::ServingHostnames.
    rt.update(|w, _| {
        sync_edit(
            w.settings.list_input_mut(keys::SERVING_HOSTNAMES),
            "workstation.home.arpa:8443",
        );
    });
    rt.frame(0.0);
    press(&mut rt, &add_key);
    let mutations = setting_mutations(&mut replies);
    assert_eq!(mutations.len(), 1);
    assert_eq!(
        mutations[0].1,
        SettingMutation::ServingHostnames {
            value: Some(vec!["workstation.home.arpa:8443".to_owned()])
        }
    );
}

#[test]
fn preview_browser_policy_setting_edits_and_resets_from_general_tab() {
    let key = shaman_protocol::settings::keys::VISUALS_PREVIEW_BROWSER;
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    let index = group_rows(SCHEMA, SettingGroup::General)
        .iter()
        .position(|d| d.key == key)
        .expect("visuals.previewBrowser stands in General");
    rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));

    // Automatic (default) -> Manual -> Disabled via →, then ⌘D resets to default.
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman_protocol::PreviewBrowserMode::Manual),
        }]
    );

    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::VisualsPreviewBrowser {
            value: Some(shaman_protocol::PreviewBrowserMode::Disabled),
        }]
    );

    send_char(&mut rt, 'd', primary_mods(Platform::Mac));
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::VisualsPreviewBrowser { value: None }]
    );
}

#[test]
fn remote_access_shows_passive_serving_summary_and_coalesced_remote_check() {
    use crate::run::own::{OwnAnswer, OwnRequest};
    use crate::settings::serving::{
        SUMMARY_DISCLOSURE_KEY, SUMMARY_DISCOVERY_KEY, SUMMARY_HOSTNAMES_KEY, SUMMARY_TCP_KEY,
        remote_part_key,
    };
    use shaman_client_model::connectivity::{
        ALL_PEER_DISCLOSURE, BrowsingDiscoveryState, LOCAL_NETWORK_PERMISSION_REMEDY,
        PAUSED_ACCESS_REMEDY, WRONG_PIN_ATTEMPT_MESSAGE,
    };
    use shaman_protocol::{
        ListenerState, Remote, RemoteHealth, RemoteStatus, UnreachableReason, Way,
    };

    let (mut rt, mut replies) = attached_window(Platform::Mac);
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.serving.enabled = true;
    snapshot.settings.serving.hostnames = vec!["studio.home.arpa".to_owned()];
    snapshot.settings.serving.discovery = true;
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snapshot)));
    land(
        &mut rt,
        server(ManagedEvent::ServingListener(
            ListenerState::Open {
                address: "[::]:7443".parse().unwrap(),
            },
            true,
        )),
    );
    let remote = Remote {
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
    };
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote.clone()])));

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    rt.frame(0.0);

    // Strictly passive on open: zero connectivity checks emitted automatically.
    let initial_asks = asked(&mut replies);
    assert!(
        !initial_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Own(OwnRequest::CheckRemoteConnectivity { .. }))),
        "opening Remote access must never auto-probe remotes: {initial_asks:?}"
    );

    // Passive Serving summary separates TCP listener, LAN discovery, hostnames,
    // and all-peer disclosure (including paused peers), with zero UDP claims.
    land(&mut rt, server(ManagedEvent::InteractiveBusy(true)));
    land(
        &mut rt,
        server(ManagedEvent::InviteStanding(
            shaman_protocol::InviteStanding {
                bound: vec![],
                serial: 1,
                state: shaman_protocol::InviteState::Standing,
                ..Default::default()
            },
        )),
    );
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, "settings-serving-summary-interactive"),
        "Interactive pairing in progress"
    );
    assert_eq!(
        text_of(&rt, "settings-serving-summary-invite"),
        "An invite is ready to use"
    );
    assert!(text_of(&rt, SUMMARY_TCP_KEY).contains("[::]:7443"));
    let summary_discovery = text_of(&rt, SUMMARY_DISCOVERY_KEY);
    assert!(
        summary_discovery.contains("LAN discovery:"),
        "{summary_discovery}"
    );
    assert!(
        !summary_discovery.contains("ready for local network advertising"),
        "live desktop summary must not show staged-off discovery: {summary_discovery}"
    );
    assert!(text_of(&rt, SUMMARY_HOSTNAMES_KEY).contains("studio.home.arpa"));
    assert_eq!(text_of(&rt, SUMMARY_DISCLOSURE_KEY), ALL_PEER_DISCLOSURE);
    assert!(!text_of(&rt, SUMMARY_TCP_KEY).to_lowercase().contains("udp"));

    let manage = peers::part_key(&"a".repeat(64), "manage");
    scroll_list_to(&mut rt, &manage);
    settled(&mut rt);
    press(&mut rt, &manage);
    settled(&mut rt);
    // Paused remote access is shown separately from connection state with its remedy.
    let status = text_of(&rt, &remote_part_key("studio", "status"));
    assert!(status.contains("Connection: Connected"), "{status}");
    assert!(status.contains("Access: Access paused"), "{status}");
    assert_eq!(
        text_of(&rt, &remote_part_key("studio", "paused-remedy")),
        PAUSED_ACCESS_REMEDY
    );

    // Opening passive details shows ways, LAN discovery, and permission remedy
    // when denied — still zero network probes.
    rt.update(|w, _| {
        w.settings
            .serving
            .set_browsing_discovery_for_test(BrowsingDiscoveryState::PermissionDenied);
    });
    rt.frame(0.0);
    scroll_list_to(&mut rt, &remote_part_key("studio", "details-toggle"));
    settled(&mut rt);
    press(&mut rt, &remote_part_key("studio", "details-toggle"));
    assert!(
        asked(&mut replies)
            .iter()
            .all(|ask| !matches!(ask, Ask::Own(OwnRequest::CheckRemoteConnectivity { .. })))
    );
    assert!(text_of(&rt, &remote_part_key("studio", "ways")).contains("192.168.1.20:7443"));
    assert_eq!(
        text_of(&rt, &remote_part_key("studio", "permission-remedy")),
        LOCAL_NETWORK_PERMISSION_REMEDY
    );

    // Resume access before testing transport remedies independently.
    let mut remote = remote;
    remote.capabilities = None;
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote.clone()])));
    settled(&mut rt);
    // Explicit Check connectivity emits one bounded check and coalesces duplicate clicks.
    scroll_list_to(&mut rt, &remote_part_key("studio", "check"));
    settled(&mut rt);
    press(&mut rt, &remote_part_key("studio", "check"));
    press(&mut rt, &remote_part_key("studio", "check"));
    let check_asks: Vec<_> = asked(&mut replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Own(OwnRequest::CheckRemoteConnectivity { request_id, remote }) => {
                Some((request_id, remote))
            }
            _ => None,
        })
        .collect();
    assert_eq!(check_asks.len(), 1, "duplicate clicks must coalesce");
    assert_eq!(check_asks[0].1, "studio");

    // Login-needed result shows actionable login remedy button, and survives
    // a subsequent `Remotes` Unavailable update pushed by the server (Order B).
    crate::testing::hand_own(
        &mut rt,
        OwnAnswer::RemoteConnectivityChecked {
            request_id: check_asks[0].0,
            result: Ok(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: Some(UnreachableReason::RelayLoginNeeded {
                    relay: "https://relay.example.com".to_owned(),
                }),
                wrong_pin: false,
                host: None,
            }),
        },
    );
    assert!(find(&rt, &remote_part_key("studio", "login-remedy")).is_some());
    let mut unavailable_remote = remote.clone();
    unavailable_remote.status = RemoteStatus::Unavailable;
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![unavailable_remote.clone()])),
    );
    assert!(
        find(&rt, &remote_part_key("studio", "login-remedy")).is_some(),
        "Remotes Unavailable push after check response must preserve relay login remedy"
    );

    // Wrong-pin attempt arrives via typed `RemoteHealth::wrong_pin` without
    // ever claiming revoked or altering the saved pairing (Order A: Remotes
    // already Unavailable before check response).
    press(&mut rt, &remote_part_key("studio", "check"));
    let second_check_asks: Vec<_> = asked(&mut replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Own(OwnRequest::CheckRemoteConnectivity { request_id, remote }) => {
                Some((request_id, remote))
            }
            _ => None,
        })
        .collect();
    assert_eq!(second_check_asks.len(), 1);
    crate::testing::hand_own(
        &mut rt,
        OwnAnswer::RemoteConnectivityChecked {
            request_id: second_check_asks[0].0,
            result: Ok(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: None,
                wrong_pin: true,
                host: None,
            }),
        },
    );
    let wrong_pin = text_of(&rt, &remote_part_key("studio", "wrong-pin"));
    assert_eq!(wrong_pin, WRONG_PIN_ATTEMPT_MESSAGE);
    assert!(!wrong_pin.to_lowercase().contains("revoked"));

    // Transitioning back to `Available` clears the stale wrong-pin result, and
    // Order B (wrong-pin check result arriving while `Remotes` still reports
    // `Available`, followed by `Remotes` `Unavailable`) preserves wrong-pin.
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote.clone()])));
    assert!(
        find(&rt, &remote_part_key("studio", "wrong-pin")).is_none(),
        "transition to Available must clear prior wrong-pin observation"
    );
    press(&mut rt, &remote_part_key("studio", "check"));
    let third_check_asks: Vec<_> = asked(&mut replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Own(OwnRequest::CheckRemoteConnectivity { request_id, remote }) => {
                Some((request_id, remote))
            }
            _ => None,
        })
        .collect();
    assert_eq!(third_check_asks.len(), 1);
    crate::testing::hand_own(
        &mut rt,
        OwnAnswer::RemoteConnectivityChecked {
            request_id: third_check_asks[0].0,
            result: Ok(RemoteHealth {
                protocol_version: None,
                status: RemoteStatus::Unavailable,
                unreachable: None,
                wrong_pin: true,
                host: None,
            }),
        },
    );
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![unavailable_remote])),
    );
    assert_eq!(
        text_of(&rt, &remote_part_key("studio", "wrong-pin")),
        WRONG_PIN_ATTEMPT_MESSAGE,
        "Remotes Unavailable push after wrong-pin response must preserve wrong-pin guidance"
    );

    // Updating the remote's ways expires the cached observation.
    let mut changed = remote;
    changed
        .ways
        .push(Way::Direct("10.0.0.5:7443".parse().unwrap()));
    land(&mut rt, server(ManagedEvent::Remotes(vec![changed])));
    assert!(
        find(&rt, &remote_part_key("studio", "wrong-pin")).is_none(),
        "way change must expire prior check observation"
    );

    // Turning the listener off hides the open-listener disclosure notice even
    // while `serving.enabled` stays true (disclosure comes strictly from the model).
    land(
        &mut rt,
        server(ManagedEvent::ServingListener(ListenerState::Off, false)),
    );
    assert!(
        find(&rt, SUMMARY_DISCLOSURE_KEY).is_none(),
        "open-listener disclosure must not render when listener is off"
    );
}

#[test]
fn visual_display_setting_edits_and_resets_from_transcript_tab() {
    let key = shaman_protocol::settings::keys::VISUALS_DISPLAY;
    let (mut rt, mut replies) = attached_window(Platform::Mac);
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);

    press(&mut rt, &nav_key(SettingGroup::Transcript));
    let index = group_rows(SCHEMA, SettingGroup::Transcript)
        .iter()
        .position(|d| d.key == key)
        .expect("visuals.display stands in Transcript");
    rt.update(move |w, tx| w.focus_setting_row(index, true, tx));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some(row_key(key).as_str()));

    // Interactive (default) -> On demand -> Static via →, then ⌘D resets to default.
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::VisualsDisplay {
            value: Some(shaman_protocol::VisualDisplayMode::OnDemand),
        }]
    );

    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::VisualsDisplay {
            value: Some(shaman_protocol::VisualDisplayMode::Static),
        }]
    );

    send_char(&mut rt, 'd', primary_mods(Platform::Mac));
    assert_eq!(
        setting_mutations(&mut replies)
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        vec![SettingMutation::VisualsDisplay { value: None }]
    );
}

#[test]
fn phase_2_desktop_serving_udp_diagnostics_carrying_paths_and_redacted_history_copy() {
    use crate::settings::serving::{SUMMARY_UDP_KEY, SUMMARY_WARNINGS_KEY, remote_part_key};
    use shaman_protocol::{
        ActiveConnectionDetail, ConnectivityTransitionKind, ListenerState, RedactedHistoryEntry,
        Remote, RemoteAttemptDetail, RemoteConnectivitySnapshot, RemoteDiagnosticReason,
        RemoteStatus, ServingForwardingWarning, ServingPathKind, ServingSettings, UdpBindStatus,
        Way,
    };

    let (mut rt, _replies) = attached_window(Platform::Mac);
    let mut snapshot = SettingsSnapshot::default();
    snapshot.settings.serving = ServingSettings {
        enabled: true,
        listener: true,
        port: 7443,
        udp_port: shaman_protocol::ServingUdpPort::Auto,
        bind_address: "::".parse().unwrap(),
        relays: Vec::new(),
        hostnames: vec!["studio.home.arpa".to_owned()],
        discovery: true,
    };
    land(&mut rt, server(ManagedEvent::SettingsSnapshot(snapshot)));
    land(
        &mut rt,
        server(ManagedEvent::ServingListener(
            ListenerState::Open {
                address: "[::]:7443".parse().unwrap(),
            },
            true,
        )),
    );
    let remote = Remote {
        edit_revision: Default::default(),
        name: "studio".to_owned(),
        fingerprint: "a".repeat(64),
        ways: vec![Way::Direct("192.168.1.20:7443".parse().unwrap())],
        status: RemoteStatus::Available,
        icon: None,
        capabilities: None,
        posture_ceiling: None,
        identity: None,
        network_sharing: Default::default(),
    };
    land(&mut rt, server(ManagedEvent::Remotes(vec![remote])));

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    press(&mut rt, &nav_key(SettingGroup::RemoteAccess));
    rt.frame(0.0);

    rt.update(|w, _| {
        w.settings.serving.set_udp_standing_for_test(
            UdpBindStatus::Failed {
                requested_port: Some(8443),
                reason: "address in use".to_owned(),
            },
            vec![ServingForwardingWarning::ExplicitUdpBindFailed {
                requested_port: 8443,
                reason: "address in use".to_owned(),
            }],
        );
        w.settings
            .serving
            .set_connectivity_for_test(RemoteConnectivitySnapshot {
                remote: "studio".to_owned(),
                selected_work_path: Some(ServingPathKind::DirectQuic),
                connections: vec![
                    ActiveConnectionDetail {
                        path: ServingPathKind::DirectQuic,
                        connections: 1,
                        carrying_selected_work: true,
                        this_device_carrier: None,
                        remote_carrier: None,
                    },
                    ActiveConnectionDetail {
                        path: ServingPathKind::DirectTcp,
                        connections: 1,
                        carrying_selected_work: false,
                        this_device_carrier: None,
                        remote_carrier: None,
                    },
                ],
                validated_backup: None,
                attempts: vec![RemoteAttemptDetail {
                    label: "Trying direct HTTP/3".to_owned(),
                }],
                way_checks: Vec::new(),
                last_check_age_ms: Some(12_000),
                udp_suppressed: true,
                diagnostic_reason: Some(RemoteDiagnosticReason::UdpDidNotAnswer),
                history: vec![RedactedHistoryEntry {
                    elapsed_ms: 4_000,
                    remote_slot: 1,
                    transition: ConnectivityTransitionKind::UdpSuppressed,
                    path: Some(ServingPathKind::DirectTcp),
                    reason: RemoteDiagnosticReason::UdpDidNotAnswer,
                    repeat_count: 2,
                    ..Default::default()
                }],
                redacted_history_copy: String::new(),
                ..Default::default()
            });
    });
    rt.frame(0.0);

    let manage = peers::part_key(&"a".repeat(64), "manage");
    scroll_list_to(&mut rt, &manage);
    settled(&mut rt);
    press(&mut rt, &manage);
    settled(&mut rt);
    assert!(text_of(&rt, SUMMARY_UDP_KEY).contains("failed to bind fixed UDP port 8443"));
    assert!(text_of(&rt, SUMMARY_WARNINGS_KEY).contains("TCP remains open"));

    scroll_list_to(&mut rt, &remote_part_key("studio", "details-toggle"));
    settled(&mut rt);
    press(&mut rt, &remote_part_key("studio", "details-toggle"));
    rt.frame(0.0);

    assert!(text_of(&rt, &remote_part_key("studio", "selected-work")).contains("Direct · QUIC"));
    let active = text_of(&rt, &remote_part_key("studio", "connections"));
    assert!(active.contains("Direct · QUIC") && active.contains("Direct · TCP"));
    assert!(text_of(&rt, &remote_part_key("studio", "attempts")).contains("Trying direct HTTP/3"));
    assert!(text_of(&rt, &remote_part_key("studio", "check-age")).contains("Checked 12s ago"));
    let diag = text_of(&rt, &remote_part_key("studio", "diagnostic"));
    assert!(diag.contains("UDP didn't answer"), "{diag}");
    assert!(!diag.to_ascii_lowercase().contains("firewall"), "{diag}");
    let history = text_of(&rt, &remote_part_key("studio", "history"));
    assert!(history.contains("UDP didn't answer"), "{history}");
    assert!(!history.contains("studio"), "{history}");
    assert!(!history.contains("192.168."), "{history}");
}

#[test]
fn connection_details_ignore_a_reused_name() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-connection-details");
    settled(&mut rt);
    let key = super::serving::remote_part_key("studio", "connections");
    assert_eq!(text_of(&rt, &key).matches("Unknown").count(), 2);
    rt.update(|w, _| {
        let mut replacement = w.model.remotes().named("studio").unwrap().clone();
        let id = w.model.begin_connectivity_check(&replacement).unwrap();
        replacement.fingerprint = "different-pin".into();
        fixtures::remotes(w, vec![replacement]);
        assert!(w.model.access_reading().check_target(id).is_none());
    });
}

#[test]
fn remote_editor_tracks_a_relabelled_pin_and_explains_removal() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-edit");
    settled(&mut rt);
    rt.update(|w, _| {
        let mut current = w.model.remotes().named("studio").unwrap().clone();
        let mut replacement = current.clone();
        replacement.fingerprint = "different-pin".into();
        current.name = "desk".into();
        fixtures::remotes(w, vec![replacement, current]);
    });
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, "remote-edit-error"),
        shaman_client_model::remote_edit::CHANGED
    );
    assert_eq!(rt.state.settings.remote_name.text, "studio");
    rt.update(|w, _| fixtures::remotes(w, vec![]));
    settled(&mut rt);
    assert!(rt.state.model.access_reading().editor.draft().is_none());
    assert!(text_of(&rt, "remote-edit-notice").contains("removed"));
}

#[test]
fn remote_edit_switch_keeps_the_draft_until_discard_is_confirmed() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-edit");
    settled(&mut rt);
    press(&mut rt, "remote-edit-next");
    let icon = rt
        .state
        .model
        .access_reading()
        .editor
        .draft()
        .unwrap()
        .icon
        .clone();
    assert!(icon.is_some());
    for confirm in [false, true] {
        rt.update(|w, tx| w.show_settings_group(SettingGroup::General, true, tx));
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("access-discard-cancel"));
        if confirm {
            press(&mut rt, "access-discard-confirm");
        } else {
            press(&mut rt, "access-discard-cancel");
            settled(&mut rt);
            assert_eq!(
                rt.state.model.access_reading().editor.draft().unwrap().icon,
                icon
            );
        }
    }
    settled(&mut rt);
    assert_eq!(rt.state.settings.group, SettingGroup::General);
    assert!(rt.state.model.access_reading().editor.draft().is_none());
    assert!(rt.state.settings.remote_name.text.is_empty());
}

#[test]
fn remote_editor_escape_returns_to_the_opener_and_enter_reopens_it() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-edit");
    settled(&mut rt);
    let pin = rt
        .state
        .model
        .remotes()
        .named("studio")
        .unwrap()
        .fingerprint
        .clone();
    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);
    assert!(rt.state.settings.is_open());
    assert!(rt.state.model.access_reading().editor.draft().is_none());
    assert_eq!(focused(&rt), Some(format!("remote-edit-{pin}-studio-open")));
    send_key(&mut rt, Key::Enter, BARE);
    settled(&mut rt);
    assert!(rt.state.model.access_reading().editor.editing(&pin));
}

#[test]
fn remote_edit_close_keeps_pending_work() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-saving");
    settled(&mut rt);
    scroll_list_to(&mut rt, "remote-edit-cancel");
    press(&mut rt, "remote-edit-cancel");
    let editor = &rt.state.model.access_reading().editor;
    assert!(editor.busy() && editor.draft().is_none());
}

#[test]
fn remote_icon_search_only_changes_the_private_draft() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-remote-icons");
    settled(&mut rt);
    let key = "remote-edit-choose-md-bug";
    scroll_list_to(&mut rt, key);
    press(&mut rt, key);
    assert_eq!(
        rt.state
            .model
            .access_reading()
            .editor
            .draft()
            .unwrap()
            .icon
            .as_deref(),
        Some("md-bug")
    );
    assert!(
        rt.state
            .model
            .remotes()
            .named("studio")
            .unwrap()
            .icon
            .is_none()
    );
}

#[test]
fn remote_edit_keeps_reserved_input_focused() {
    let mut rt = Opening::new().open().rt;
    for scene in ["settings-remote-edit", "settings-remote-invalid"] {
        crate::testing::pose(&mut rt, scene);
        settled(&mut rt);
        assert!(find(&rt, "remote-edit-name").is_some());
    }
    scroll_list_to(&mut rt, "remote-edit-save");
    press(&mut rt, "remote-edit-save");
    assert!(rt.state.settings.remote_name.focused);
    assert_eq!(rt.state.settings.remote_name.text, "Everywhere");
    assert!(text_of(&rt, "remote-edit-error").contains("reserved"));
    send_text(&mut rt, "X");
    assert!(rt.state.settings.remote_name.text.contains('X'));
    assert!(rt.state.settings.remote_icon_query.text.is_empty());
}

#[test]
fn serving_and_invite_commands_start_at_explicit_activation_on_a_fresh_machine() {
    for platform in Platform::ALL {
        for command in [
            SemanticCommandId::ServeOpen,
            SemanticCommandId::InviteComputer,
            SemanticCommandId::ServeInvitePhone,
        ] {
            let (mut rt, mut replies) = attached_window(platform);
            crate::testing::access_snapshot(&mut rt);
            rt.update(move |w, tx| {
                assert!(w.run_command(command, tx));
            });
            settled(&mut rt);
            assert_eq!(focused(&rt), Some(row_key("serving.enabled")));
            assert!(rt.state.model.invite_ways().is_none());
            assert!(setting_mutations(&mut replies).is_empty());
        }
    }
}

#[test]
fn serving_commands_switch_an_open_settings_sheet_to_remote_access() {
    for command in [
        SemanticCommandId::ServeOpen,
        SemanticCommandId::InviteComputer,
        SemanticCommandId::ServeInvitePhone,
    ] {
        let mut rt = Opening::new().open().rt;
        let _replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        rt.update(|w, tx| {
            w.open_settings(tx);
            w.show_settings_group(SettingGroup::General, false, tx);
        });
        settled(&mut rt);
        rt.update(move |w, tx| {
            assert!(w.run_command(command, tx));
        });
        settled(&mut rt);
        assert_eq!(rt.state.settings.group, SettingGroup::RemoteAccess);
        assert_eq!(focused(&rt), Some(row_key("serving.enabled")));
    }
}

#[test]
fn both_devices_open_the_same_unspent_review() {
    for command in [
        SemanticCommandId::InviteComputer,
        SemanticCommandId::ServeInvitePhone,
    ] {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-ways");
        settled(&mut rt);
        press(&mut rt, "invite-ways");
        assert!(rt.state.model.invite_ways().is_none());
        rt.update(move |w, tx| {
            assert!(w.run_command(command, tx));
        });
        settled(&mut rt);
        assert!(rt.state.model.invite_ways().is_some());
        assert!(!rt.state.model.issuance().pending());
        assert!(setting_mutations(&mut replies).is_empty());
        activate_invite(&mut rt, "invite-create");
        finish_reviewed_invite(&mut rt, &mut replies, 0);
        assert_eq!(
            find(&rt, "invite-qr").is_some(),
            command == SemanticCommandId::ServeInvitePhone
        );
        assert!(find(&rt, "invite-copy").is_some());
    }
}

#[test]
fn phone_shortcut_keeps_the_current_review_and_shows_the_qr_after_confirmation() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-invite-ways");
    settled(&mut rt);
    activate_invite(&mut rt, "invite-share");
    let reviewed = rt.state.model.invite_ways().unwrap().request.unwrap();
    activate_invite(&mut rt, "access-serve.invite.phone");
    assert_eq!(
        rt.state.model.invite_ways().unwrap().request,
        Some(reviewed)
    );
    assert!(!rt.state.model.issuance().pending());
    activate_invite(&mut rt, "invite-create");
    finish_reviewed_invite(&mut rt, &mut replies, 0);
    assert!(find(&rt, "invite-qr").is_some());
}

#[test]
fn serving_review_and_stop_are_keyboard_actions() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-serving-confirm");
    settled(&mut rt);
    assert!(text_of(&rt, "identity-setup-detail").contains("VPN"));
    assert!(find(&rt, "identity-setup-purpose").is_none());
    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);
    assert!(find(&rt, "identity-setup").is_none());
    assert!(setting_mutations(&mut replies).is_empty());
    crate::testing::pose(&mut rt, "settings-serving-confirm");
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("identity-setup-cancel"));
    send_key(&mut rt, Key::Tab, BARE);
    send_key(&mut rt, Key::Enter, BARE);
    let sent = asked(&mut replies);
    assert!(sent.iter().any(|ask| {
        matches!(ask, Ask::Runtime(RuntimeRequest::Identity(request))
            if matches!(request.operation, shaman_client_model::identity_step::IdentityOperation::Activate(_)))
    }));
    use shaman_client_model::identity_step::{IdentityAnswer, IdentityResult};
    let id = rt.state.model.identity_step.id().unwrap();
    land(&mut rt, settings_as(|s| s.serving.enabled = true));
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::Identity(IdentityAnswer {
            id,
            result: IdentityResult::ServingChanged(Ok(())),
        }),
    );
    settled(&mut rt);
    assert_eq!(focused(&rt), Some(row_key("serving.enabled")));
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused(&rt).as_deref(), Some(serving::STOP_KEY));
    send_key(&mut rt, Key::Enter, BARE);
    assert!(matches!(
        setting_mutations(&mut replies).as_slice(),
        [(_, SettingMutation::ServingEnabled { value: Some(false) })]
    ));
}

#[test]
fn serving_scenes_distinguish_an_accepted_start_from_a_partial_start() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-serving-starting");
    settled(&mut rt);
    assert!(text_of(&rt, "identity-setup-detail").contains("Turning on serving"));
    send_key(&mut rt, Key::Escape, BARE);
    crate::testing::pose(&mut rt, "settings-serving-partial");
    settled(&mut rt);
    assert!(text_of(&rt, "settings-serving-summary-state").contains("running without TCP"));
    assert!(text_of(&rt, "settings-serving-summary-ways").contains("https://relay.example"));
    scroll_list_to(&mut rt, serving::RETRY_KEY);
    press(&mut rt, serving::RETRY_KEY);
    settled(&mut rt);
    press(&mut rt, "identity-setup-accept");
    use shaman_client_model::identity_step::{IdentityAnswer, IdentityResult};
    let id = rt.state.model.identity_step.id().unwrap();
    crate::testing::hand(
        &mut rt,
        RuntimeEvent::Identity(IdentityAnswer {
            id,
            result: IdentityResult::ServingChanged(Err("Port already in use".into())),
        }),
    );
    settled(&mut rt);
    assert!(text_of(&rt, &row_error_key("serving.enabled")).contains("Port already in use"));
    assert_eq!(focused(&rt), Some(row_key("serving.enabled")));
}

#[test]
fn invite_address_validation_rebinding_and_cancel_are_accessible() {
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-address-error");
        rt.update(|w, _| {
            w.platform = platform;
            w.model
                .hear_invite_udp(shaman_protocol::UdpBindStatus::Failed {
                    requested_port: Some(444),
                    reason: "address in use".into(),
                });
        });
        settled(&mut rt);
        let check = |rt: &Runtime<Window>, key: &str, role: &str, label: &str| {
            let e = element(rt, key);
            assert_eq!(e.role, role, "{key}");
            assert_eq!(e.label.as_deref(), Some(label), "{key}");
        };
        check(&rt, "invite-address", "textbox", "Address for this invite");
        check(
            &rt,
            "invite-address-cancel",
            "button",
            "Cancel address edit",
        );
        check(
            &rt,
            "invite-way-note-mapping",
            "status",
            shaman_client_model::invite_ways::MAPPING_CHANGED,
        );
        check(
            &rt,
            "invite-way-note-udp-failed",
            "status",
            "TCP available · UDP unavailable on port 444 · address in use",
        );
        for input in ["host:0", "example.org (udp 80)"] {
            rt.update(|w, _| sync_edit(w.settings.list_input_mut("invite-address"), input));
            settled(&mut rt);
            scroll_list_to(&mut rt, "invite-address-save");
            press(&mut rt, "invite-address-save");
            settled(&mut rt);
            check(
                &rt,
                "invite-address-error",
                "alert",
                &shaman_protocol::EndpointParseError::InvalidPort.to_string(),
            );
        }
        scroll_list_to(&mut rt, "invite-address-cancel");
        press(&mut rt, "invite-address-cancel");
        settled(&mut rt);
        assert!(find(&rt, "invite-address-error").is_none());
        assert!(
            rt.state
                .settings
                .list_input("invite-address")
                .text
                .is_empty()
        );
        let key = "invite-edit-edge.example:443 (udp 444)";
        scroll_list_to(&mut rt, key);
        press(&mut rt, key);
        rt.update(|w, _| {
            sync_edit(
                w.settings.list_input_mut("invite-address"),
                "new.example:444",
            )
        });
        settled(&mut rt);
        scroll_list_to(&mut rt, "invite-address-save");
        press(&mut rt, "invite-address-save");
        settled(&mut rt);
        let extras = &rt.state.model.invite_choices().unwrap().extras;
        assert_eq!(extras.names[0].to_string(), "new.example:444");
        assert_eq!(extras.manual.len(), 2);
        for ip in ["198.51.100.10:8443", "[2001:db8::1]:443 (udp 443)"] {
            let key = format!("invite-details-{ip}");
            let e = element(&rt, &key);
            assert_eq!(e.role, "status");
            assert!(e.label.as_deref().unwrap().contains("UDP unavailable"));
        }
        rt.update(|w, _| {
            let extras = w.model.invite_extras_mut().unwrap();
            for i in 1..=shaman_protocol::MAX_DIRECT_ADDRESSES - 2 {
                extras
                    .save_endpoint(None, &format!("192.0.2.{i}:443"))
                    .unwrap();
            }
            sync_edit(
                w.settings.list_input_mut("invite-address"),
                "192.0.2.99:443",
            );
        });
        settled(&mut rt);
        scroll_list_to(&mut rt, "invite-address-save");
        press(&mut rt, "invite-address-save");
        settled(&mut rt);
        check(
            &rt,
            "invite-address-error",
            "alert",
            "Add at most 64 entries of this kind.",
        );
        assert!(setting_mutations(&mut replies).is_empty());
    }
}

#[test]
fn address_edit_and_share_require_separate_confirmation() {
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-ways");
        rt.update(|w, _| {
            w.platform = platform;
            sync_edit(
                w.settings.list_input_mut("invite-address"),
                "edge.example:443 (udp 444)",
            );
        });
        settled(&mut rt);
        for (key, label) in [
            ("invite-address-save", "Add address"),
            (
                "invite-edit-edge.example:443 (udp 444)",
                "Edit edge.example:443 (udp 444)",
            ),
            ("invite-address-save", "Save address"),
            (
                "invite-share-edge.example:443 (udp 444)",
                "Share edge.example:443 (udp 444) with all paired devices",
            ),
        ] {
            scroll_list_to(&mut rt, key);
            let e = element(&rt, key);
            assert_eq!(e.role, "button");
            assert_eq!(e.label.as_deref(), Some(label));
            press(&mut rt, key);
            settled(&mut rt);
        }
        assert!(setting_mutations(&mut replies).is_empty());
        assert_eq!(
            rt.state.settings.list_input("serving.hostnames").text,
            "edge.example:443 (udp 444)"
        );
        let key = "invite-remove-edge.example:443 (udp 444)";
        let remove = element(&rt, key);
        assert_eq!(remove.role, "button");
        assert_eq!(
            remove.label.as_deref(),
            Some("Remove edge.example:443 (udp 444)")
        );
        scroll_list_to(&mut rt, key);
        press(&mut rt, key);
        assert!(
            rt.state
                .model
                .invite_choices()
                .unwrap()
                .extras
                .names
                .is_empty()
        );
    }
}

#[test]
fn invite_review_keeps_choices_and_cancels_without_editing_settings() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-invite-ways");
    settled(&mut rt);
    assert!(find(&rt, "invite-wsl").is_some());
    assert!(!rt.state.model.invite_choices().unwrap().wsl);
    scroll_list_to(&mut rt, "invite-network");
    press(&mut rt, "invite-network");
    assert!(!rt.state.model.invite_choices().unwrap().network);
    press(&mut rt, "invite-ways");
    assert!(rt.state.model.invite_choices().is_none());
    assert!(rt.state.model.settings().serving.enabled);
    assert!(setting_mutations(&mut replies).is_empty());
}

#[test]
fn invite_refresh_keeps_focus_and_choices_without_probing_or_selecting_new_relays() {
    use crate::run::own::OwnRequest;
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-invite-expanded");
    settled(&mut rt);
    assert!(text_of(&rt, "invite-way-note-addresses").contains("192.168.1.5"));
    scroll_list_to(&mut rt, "invite-network");
    press(&mut rt, "invite-network");
    settled(&mut rt);
    assert!(find(&rt, "invite-way-note-addresses").is_none());
    assert!(find(&rt, "invite-way-note-omitted").is_some());
    rt.update(|_, tx| tx.focus_when_shown("invite-network", true));
    settled(&mut rt);
    let mut listing = rt.state.model.access_reading().relays.clone().unwrap();
    listing.revision += 1;
    listing.relays[1].state = shaman_protocol::RelayState::LoggedIn;
    listing.relays[1].serve_through = true;
    land(&mut rt, server(ManagedEvent::Relays(listing)));
    land(
        &mut rt,
        server(ManagedEvent::ServingDirectAddresses(
            shaman_protocol::InviteSources {
                addresses: vec!["192.168.1.6:8443".parse().unwrap()],
                wsl_port: Some(50100),
                ..Default::default()
            },
        )),
    );
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("invite-network"));
    let choices = rt.state.model.invite_choices().unwrap();
    assert!(!choices.network && !choices.wsl);
    assert!(!choices.relays.contains("https://west.example"));
    assert!(find(&rt, "invite-relay-https://west.example").is_some());
    send_key(&mut rt, Key::Escape, BARE);
    settled(&mut rt);
    assert_eq!(focused(&rt).as_deref(), Some("invite-ways"));
    assert!(rt.state.model.invite_choices().is_none());
    assert!(
        asked(&mut replies)
            .iter()
            .all(|ask| !matches!(ask, Ask::Own(OwnRequest::CheckRemoteConnectivity { .. })))
    );
}

#[test]
fn invite_lapsed_relay_exposes_login_and_clear() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-invite-lapsed");
    settled(&mut rt);
    let key = "invite-relay-https://relay.example";
    scroll_list_to(&mut rt, key);
    let tree = rt.accessibility_json();
    let clear = a11y_node(&tree, key).unwrap();
    assert_eq!(clear["role"], "button");
    assert!(clear["name"].as_str().unwrap().contains("Login needed"));
    let login = a11y_node(&tree, &format!("invite-recover-{key}")).unwrap();
    assert_eq!(login["role"], "button");
    assert_eq!(login["name"], "Log in");
    press(&mut rt, key);
    settled(&mut rt);
    assert!(rt.state.model.invite_choices().unwrap().relays.is_empty());
    assert!(find(&rt, key).is_none());
}

#[test]
fn invite_empty_review_has_accessible_remedies_and_does_not_select_new_wsl() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-invite-empty");
    settled(&mut rt);
    for (key, label) in [
        ("invite-configure-hostname", "Configure a hostname"),
        ("invite-add-relay", "Add a relay"),
    ] {
        scroll_list_to(&mut rt, key);
        let tree = rt.accessibility_json();
        let node = a11y_node(&tree, key).unwrap();
        assert_eq!(node["role"], "button");
        assert_eq!(node["name"], label);
    }
    land(
        &mut rt,
        server(ManagedEvent::ServingDirectAddresses(
            shaman_protocol::InviteSources {
                wsl_port: Some(50100),
                ..Default::default()
            },
        )),
    );
    settled(&mut rt);
    assert!(!rt.state.model.invite_choices().unwrap().wsl);
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-invite-wsl");
    settled(&mut rt);
    assert!(rt.state.model.invite_choices().unwrap().wsl);
    assert!(text_of(&rt, "invite-way-note-host").contains("phone"));
}

#[test]
fn invite_sole_unreachable_relay_warns_but_stays_selected() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "settings-invite-unreachable");
    settled(&mut rt);
    assert!(text_of(&rt, "invite-way-note-relay").contains("unreachable"));
    assert!(
        rt.state
            .model
            .invite_choices()
            .unwrap()
            .relays
            .contains("https://relay.example")
    );
}

#[test]
fn observer_reviews_live_terms_and_confirms_only_the_seen_replacement() {
    use crate::run::own::OwnRequest;
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-replacement");
        rt.update(|w, _| w.platform = platform);
        settled(&mut rt);
        assert!(find(&rt, "invite-copy").is_none() && find(&rt, "invite-reveal").is_none());
        assert!(text_of(&rt, "invite-live-terms").contains("Observe"));
        assert!(text_of(&rt, "invite-warning").contains("All offered ways"));
        assert!(text_of(&rt, "invite-replace-warning").contains("every earlier copy"));
        for (key, label) in [
            ("invite-cancel", "Cancel invite…"),
            ("invite-create", "Replace invite"),
        ] {
            let e = element(&rt, key);
            assert_eq!(e.role, "button");
            assert_eq!(e.label.as_deref(), Some(label));
        }
        scroll_list_to(&mut rt, "invite-cancel");
        press(&mut rt, "invite-cancel");
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some(peers::removal::CANCEL_KEY));
        send_key(&mut rt, Key::Escape, BARE);
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some("invite-cancel"));
        scroll_list_to(&mut rt, "invite-share");
        press(&mut rt, "invite-share");
        settled(&mut rt);
        let choices = rt.state.model.invite_choices().unwrap().relays.clone();
        land(
            &mut rt,
            server(ManagedEvent::InviteStanding(
                shaman_protocol::InviteStanding {
                    serial: 8,
                    ..Default::default()
                },
            )),
        );
        settled(&mut rt);
        assert!(find(&rt, "invite-create").is_none());
        let refresh = element(&rt, "invite-refresh");
        assert_eq!(refresh.role, "button");
        assert_eq!(refresh.label.as_deref(), Some("Review changes"));
        scroll_list_to(&mut rt, "invite-refresh");
        press(&mut rt, "invite-refresh");
        settled(&mut rt);
        assert_eq!(rt.state.model.issuance().sharing, Some(false));
        assert_eq!(rt.state.model.invite_choices().unwrap().relays, choices);
        scroll_list_to(&mut rt, "invite-create");
        press(&mut rt, "invite-create");
        let requests = asked(&mut replies);
        assert!(requests.iter().any(|ask| {
            matches!(ask, Ask::Own(OwnRequest::IssueInvite(_, request))
                if request.reviewed_invite == Some(8) && request.network_sharing == Some(false))
        }));
    }
}

#[test]
fn reviewed_invite_is_hidden_and_only_copied_on_request() {
    use crate::run::own::{OwnAnswer, OwnRequest};
    use shaman_protocol::{InviteStanding, InviteState, IssuedInvite, PeerGrantPreset};
    for platform in Platform::ALL {
        let opened = Opening::new().open();
        let mut rt = opened.rt;
        let copied = opened.recorded.copied;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-ways");
        let now = std::rc::Rc::new(std::cell::Cell::new(crate::testing::NOW));
        rt.update(|w, _| {
            w.platform = platform;
            w.session_clock = crate::window::SessionClock::at(now.clone());
        });
        settled(&mut rt);
        let button = |rt: &Runtime<Window>, key: &str, label: &str| {
            let e = element(rt, key);
            assert_eq!(e.role, "button");
            assert_eq!(e.label.as_deref(), Some(label));
        };
        scroll_list_to(&mut rt, "invite-ways");
        press(&mut rt, "invite-ways");
        settled(&mut rt);
        button(&rt, "invite-phone", "Invite a phone");
        scroll_list_to(&mut rt, "invite-phone");
        press(&mut rt, "invite-phone");
        settled(&mut rt);
        button(&rt, "invite-share", "Share connection details · On");
        scroll_list_to(&mut rt, "invite-share");
        press(&mut rt, "invite-share");
        settled(&mut rt);
        button(&rt, "invite-share", "Share connection details · Off");
        press(&mut rt, "invite-share");
        settled(&mut rt);
        button(&rt, "invite-access", "Edit permissions");
        button(&rt, "invite-create", "Create invite");
        scroll_list_to(&mut rt, "invite-create");
        press(&mut rt, "invite-create");
        let (id, request) = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Own(OwnRequest::IssueInvite(id, r)) => Some((id, r)),
                _ => None,
            })
            .expect("one reviewed request");
        assert_eq!(request.reviewed_invite, Some(0));
        assert_eq!(request.grant, PeerGrantPreset::Operate.grant().into());
        let secret = "shaman-v2-".to_owned() + &"a".repeat(1100);
        assert!(find(&rt, "invite-copy").is_none());
        crate::testing::hand_own(
            &mut rt,
            OwnAnswer::InviteIssued(
                id,
                Ok(IssuedInvite {
                    direct: vec![],
                    serial: 7,
                    invite: secret.clone().into(),
                    ways: request.ways,
                    expires_at: std::time::SystemTime::UNIX_EPOCH
                        + std::time::Duration::from_millis(crate::testing::NOW + 600_000),
                }),
            ),
        );
        settled(&mut rt);
        let qr = element(&rt, "invite-qr");
        assert_eq!(qr.role, "image");
        assert_eq!(qr.label.as_deref(), Some("One-use invite QR code"));
        button(&rt, "invite-toggle-qr", "Hide QR code");
        button(&rt, "invite-copy", "Copy invite");
        button(&rt, "invite-reveal", "Show invite");
        assert_eq!(focused(&rt).as_deref(), Some("invite-copy"));
        land(
            &mut rt,
            server(ManagedEvent::InviteStanding(InviteStanding {
                serial: 7,
                state: InviteState::Standing,
                ..Default::default()
            })),
        );

        assert!(find(&rt, "invite-secret").is_none());
        assert!(copied.borrow().is_empty());
        send_key(&mut rt, Key::Enter, BARE);
        assert_eq!(copied.borrow().as_slice(), std::slice::from_ref(&secret));
        settled(&mut rt);
        assert!(text_of(&rt, "invite-result").contains("Invite copied"));
        opened.recorded.fail_invite.set(true);
        send_key(&mut rt, Key::Enter, BARE);
        settled(&mut rt);
        assert!(text_of(&rt, "invite-result").contains("manually"));
        scroll_list_to(&mut rt, "invite-reveal");
        press(&mut rt, "invite-reveal");
        settled(&mut rt);
        let shown = element(&rt, "invite-secret");
        assert_eq!(shown.role, "text");
        assert_eq!(shown.label.as_deref(), Some("Complete invite"));
        assert_eq!(text_of(&rt, "invite-secret"), secret);
        button(&rt, "invite-reveal", "Hide invite");
        scroll_list_to(&mut rt, "invite-toggle-qr");
        press(&mut rt, "invite-toggle-qr");
        settled(&mut rt);
        assert!(find(&rt, "invite-qr").is_none());
        button(&rt, "invite-toggle-qr", "Show QR code");
        press(&mut rt, "invite-toggle-qr");
        settled(&mut rt);
        assert!(find(&rt, "invite-qr").is_some());
        assert!(text_of(&rt, "invite-time").contains("10:00"));
        rt.update(|w, tx| w.show_settings_group(SettingGroup::General, true, tx));
        settled(&mut rt);
        assert!(find(&rt, "invite-secret").is_none());
        rt.update(|w, tx| w.show_settings_group(SettingGroup::RemoteAccess, true, tx));
        settled(&mut rt);
        assert!(find(&rt, "invite-secret").is_none());
        scroll_list_to(&mut rt, "invite-reveal");
        press(&mut rt, "invite-reveal");
        settled(&mut rt);
        assert_eq!(text_of(&rt, "invite-secret"), secret);
        now.set(crate::testing::NOW + 600_000);
        rt.frame(1.1);
        settled(&mut rt);
        assert!(!rt.state.model.issuance().showing_qr);
        assert!(find(&rt, "invite-qr").is_none());
        assert!(find(&rt, "invite-secret").is_none());
        assert!(find(&rt, "invite-copy").is_none());
        assert!(find(&rt, "invite-cancel").is_none());
        button(&rt, "invite-ways", "Review invite ways");
        land(
            &mut rt,
            server(ManagedEvent::InviteStanding(InviteStanding {
                serial: 7,
                state: InviteState::Expired,
                ..Default::default()
            })),
        );
        settled(&mut rt);
        assert!(find(&rt, "invite-secret").is_none() && find(&rt, "invite-copy").is_none());
        assert_eq!(*copied.borrow(), [secret]);
    }
}

#[test]
fn an_invite_refusal_preserves_the_review_and_a_late_success_survives_closing_settings() {
    use crate::run::own::OwnAnswer;
    use shaman_client_model::invite_ways::IssueFailure;
    use shaman_protocol::{IssuedInvite, SessionError, SessionErrorCode};
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let _replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-permissions");
        rt.update(|w, _| w.platform = platform);
        settled(&mut rt);
        let review = rt.state.model.invite_ways().unwrap().request.unwrap();
        let start = |rt: &mut Runtime<Window>| {
            let mut id = None;
            rt.update(|w, _| id = Some(w.model.start_issuance(&review, w.invite_now()).unwrap().0));
            id.unwrap()
        };
        let id = start(&mut rt);
        settled(&mut rt);
        let tree = rt.accessibility_json();
        for key in ["invite-ways", "invite-share", "invite-create"] {
            assert!(
                a11y_states(a11y_node(&tree, key).unwrap()).contains(&"disabled"),
                "{key}"
            );
        }
        for key in ["invite-presets-control", "invite-ceilings"] {
            let group = a11y_node(&tree, key).unwrap();
            let choices = group["children"].as_array().unwrap();
            assert!(
                !choices.is_empty() && choices.iter().all(|c| a11y_states(c).contains(&"disabled")),
                "{group}"
            );
        }
        let reason = "Network addresses changed. Review the ways and create the invite again.";
        let refusal = SessionError::new(SessionErrorCode::InvalidInviteWays, reason);
        crate::testing::hand_own(
            &mut rt,
            OwnAnswer::InviteIssued(id, Err(IssueFailure::Refused(Box::new(refusal)))),
        );
        settled(&mut rt);
        assert_eq!(text_of(&rt, "invite-result"), reason);
        assert!(rt.state.model.issuance().expanded);
        assert_eq!(
            rt.state.model.invite_ways().unwrap().request.as_ref(),
            Some(&review)
        );
        let id = start(&mut rt);
        rt.update(|w, tx| w.close_settings(tx));
        assert!(rt.state.model.issuance().pending());
        let expiry = std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(rt.state.session_clock.now().0 + 600_000);
        crate::testing::hand_own(
            &mut rt,
            OwnAnswer::InviteIssued(
                id,
                Ok(IssuedInvite {
                    direct: vec![],
                    serial: 1,
                    invite: "private".into(),
                    ways: review.ways,
                    expires_at: expiry,
                }),
            ),
        );
        settled(&mut rt);
        assert!(!rt.state.settings.is_open());
        assert_ne!(focused(&rt).as_deref(), Some("invite-copy"));
        assert!(
            rt.state
                .model
                .private_invite(expiry - std::time::Duration::from_secs(1))
                .is_some()
        );
        assert!(!rt.state.model.issuance().revealed);
        rt.update(|w, tx| {
            w.open_settings(tx);
            w.show_settings_group(
                shaman_protocol::settings::SettingGroup::RemoteAccess,
                true,
                tx,
            );
        });
        settled(&mut rt);
        assert!(find(&rt, "invite-copy").is_some());
        assert!(find(&rt, "invite-secret").is_none());
    }
}

#[test]
fn redeemed_invite_can_be_managed_dismissed_and_withdrawn_with_the_peer() {
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let _replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-handoff");
        rt.update(|w, _| {
            w.platform = platform;
            w.model.cancel_invite_ways();
        });
        let peer = fixtures::peer(
            "desk",
            "abcd1234",
            shaman_protocol::PeerGrantPreset::Observe.grant(),
        );
        land(&mut rt, server(ManagedEvent::Peers(vec![peer.clone()])));
        let spent = |serial| {
            server(ManagedEvent::InviteStanding(
                shaman_protocol::InviteStanding {
                    serial,
                    state: shaman_protocol::InviteState::Spent,
                    redeemed_by: Some(peer.clone()),
                    ..Default::default()
                },
            ))
        };
        land(&mut rt, spent(1));
        settled(&mut rt);
        assert!(text_of(&rt, "invite-paired").contains(&peer.name));
        assert!(find(&rt, "invite-result").is_none());
        let failure = shaman_client_model::invite_ways::IssueFailure::Unconfirmed;
        rt.update(|w, _| {
            w.model.begin_invite_ways();
            let review = w.model.invite_ways().unwrap().request.unwrap();
            let (id, _) = w.model.start_issuance(&review, w.invite_now()).unwrap();
            w.model.finish_issuance(id, Err(failure.clone()));
        });
        settled(&mut rt);
        assert_eq!(text_of(&rt, "invite-result"), failure.message());
        for (key, label) in [
            ("invite-manage", "Manage access"),
            ("invite-dismiss", "Dismiss"),
        ] {
            let e = element(&rt, key);
            assert_eq!(e.role, "button");
            assert_eq!(e.label.as_deref(), Some(label));
            scroll_list_to(&mut rt, key);
            press(&mut rt, key);
            settled(&mut rt);
            if key == "invite-manage" {
                assert_eq!(
                    focused(&rt),
                    Some(peers::part_key(&peer.fingerprint, "manage"))
                );
            }
        }
        assert!(find(&rt, "invite-paired").is_none());
        assert_eq!(text_of(&rt, "invite-result"), failure.message());
        land(&mut rt, spent(8));
        settled(&mut rt);
        assert!(find(&rt, "invite-paired").is_some());
        land(&mut rt, server(ManagedEvent::Peers(vec![])));
        settled(&mut rt);
        assert!(find(&rt, "invite-paired").is_none());
    }
}

fn invite_accessible(rt: &Runtime<Window>, key: &str, role: &str, label: &str) {
    let e = element(rt, key);
    assert_eq!(e.role, role, "{key}");
    assert_eq!(e.label.as_deref(), Some(label), "{key}");
}

fn activate_invite(rt: &mut Runtime<Window>, key: &str) {
    scroll_list_to(rt, key);
    press(rt, key);
    settled(rt);
}

fn finish_reviewed_invite(rt: &mut Runtime<Window>, replies: &mut Replies<Desktop>, expected: u64) {
    use crate::run::own::{OwnAnswer, OwnRequest};
    let mut issues = asked(replies).into_iter().filter_map(|ask| match ask {
        Ask::Own(OwnRequest::IssueInvite(id, r)) => Some((id, r)),
        _ => None,
    });
    let (id, request) = issues.next().expect("reviewed issuance");
    assert!(issues.next().is_none());
    assert_eq!(request.reviewed_invite, Some(expected));
    if expected != 0 {
        assert!(!request.ways.is_empty());
        assert!(
            request
                .ways
                .iter()
                .all(|w| matches!(w, shaman_protocol::Way::Direct(_)))
        );
    }
    let expires_at = rt.state.invite_now() + std::time::Duration::from_secs(600);
    crate::testing::hand_own(
        rt,
        OwnAnswer::InviteIssued(
            id,
            Ok(shaman_protocol::IssuedInvite {
                direct: vec![],
                serial: expected + 1,
                invite: crate::invite::example_with_ways(request.ways.clone()).into(),
                ways: request.ways,
                expires_at,
            }),
        ),
    );
    settled(rt);
}

#[test]
fn computer_delivery_can_show_qr_and_escape_keeps_settings_open() {
    for platform in Platform::ALL {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-ways");
        rt.update(|w, _| w.platform = platform);
        settled(&mut rt);
        activate_invite(&mut rt, "invite-ways");
        activate_invite(&mut rt, "invite-ways");
        activate_invite(&mut rt, "invite-create");
        finish_reviewed_invite(&mut rt, &mut replies, 0);
        assert!(find(&rt, "invite-qr").is_none());
        invite_accessible(&rt, "invite-toggle-qr", "button", "Show QR code");
        activate_invite(&mut rt, "invite-toggle-qr");
        invite_accessible(&rt, "invite-qr", "image", "One-use invite QR code");
        invite_accessible(
            &rt,
            "invite-scan",
            "status",
            "Scan with Shaman on your phone. Scanning alone does not pair it. Confirm access on the phone.",
        );
        assert!(rt.state.model.issuance().showing_qr);
        send_key(&mut rt, Key::Escape, BARE);
        settled(&mut rt);
        assert!(rt.state.settings.is_open());
        assert!(!rt.state.model.issuance().showing_qr);
        assert!(find(&rt, "invite-qr").is_none() && find(&rt, "invite-scan").is_none());
        assert_eq!(focused(&rt).as_deref(), Some("invite-toggle-qr"));
    }
}

#[test]
fn overflow_keeps_full_copy_until_a_smaller_replacement_is_confirmed() {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let mut replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-invite-qr-overflow");
    settled(&mut rt);
    invite_accessible(
        &rt,
        "invite-overflow",
        "status",
        "This invite exceeds the QR code limit. Copy the complete invite or choose Invite a phone and review fewer ways before creating a replacement.",
    );
    assert!(find(&rt, "invite-qr").is_none() && find(&rt, "invite-scan").is_none());
    let original = rt
        .state
        .model
        .private_invite(rt.state.invite_now())
        .unwrap()
        .invite
        .0
        .clone();
    activate_invite(&mut rt, "invite-copy");
    assert_eq!(
        opened.recorded.copied.borrow().as_slice(),
        std::slice::from_ref(&original)
    );
    for cancel in [true, false] {
        invite_accessible(&rt, "invite-ways", "button", "Create replacement");
        activate_invite(&mut rt, "invite-phone");
        let relays = rt.state.model.invite_choices().unwrap().relays.clone();
        for relay in relays {
            activate_invite(&mut rt, &format!("invite-relay-{relay}"));
        }
        activate_invite(&mut rt, "invite-network");
        assert!(find(&rt, "invite-create").is_none());
        invite_accessible(
            &rt,
            "invite-replace-warning",
            "status",
            "Replacing this invite stops every earlier copy from working. The current invite stays valid until replacement succeeds.",
        );
        activate_invite(&mut rt, "invite-network");
        invite_accessible(&rt, "invite-create", "button", "Replace invite");
        if cancel {
            activate_invite(&mut rt, "invite-ways");
            assert_eq!(
                rt.state
                    .model
                    .private_invite(rt.state.invite_now())
                    .unwrap()
                    .invite
                    .0,
                original
            );
            assert!(!rt.state.model.issuance().pending());
        }
    }
    activate_invite(&mut rt, "invite-create");
    finish_reviewed_invite(&mut rt, &mut replies, 1);
    invite_accessible(&rt, "invite-qr", "image", "One-use invite QR code");
    assert!(find(&rt, "invite-overflow").is_none());
    assert_eq!(rt.state.model.live_serial(rt.state.invite_now()), Some(2));
}

#[test]
fn leaving_remote_access_hides_the_qr_until_requested_again() {
    let mut rt = Opening::new().open().rt;
    let _replies = running(&mut rt);
    crate::testing::access_snapshot(&mut rt);
    crate::testing::pose(&mut rt, "settings-invite-qr");
    for close in [false, true] {
        settled(&mut rt);
        assert!(find(&rt, "invite-qr").is_some());
        rt.update(|w, tx| {
            if close {
                w.close_settings(tx)
            } else {
                w.show_settings_group(SettingGroup::General, true, tx)
            }
        });
        settled(&mut rt);
        assert!(!rt.state.model.issuance().showing_qr);
        assert!(find(&rt, "invite-qr").is_none());
        rt.update(|w, tx| {
            if close {
                w.open_settings(tx);
            }
            w.show_settings_group(SettingGroup::RemoteAccess, true, tx);
        });
        settled(&mut rt);
        assert!(find(&rt, "invite-qr").is_none());
        invite_accessible(&rt, "invite-toggle-qr", "button", "Show QR code");
        activate_invite(&mut rt, "invite-toggle-qr");
    }
}

#[test]
fn contact_loss_and_ended_invites_remove_private_qr_controls() {
    use shaman_protocol::{InviteStanding, InviteState, ServerShutdown, ShutdownReason};
    let standing = |serial, state| {
        ManagedEvent::InviteStanding(InviteStanding {
            serial,
            state,
            ..Default::default()
        })
    };
    for event in [
        ManagedEvent::Connecting,
        ManagedEvent::Recovering(shaman_client_model::events::RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::ZERO,
            unreachable: None,
        }),
        ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id: uuid::Uuid::nil(),
            reason: ShutdownReason::Replacement,
        }),
        standing(1, InviteState::Spent),
        standing(1, InviteState::Discarded),
        standing(1, InviteState::Expired),
        standing(2, InviteState::Standing),
    ] {
        let mut rt = Opening::new().open().rt;
        let _replies = running(&mut rt);
        crate::testing::access_snapshot(&mut rt);
        crate::testing::pose(&mut rt, "settings-invite-qr");
        settled(&mut rt);
        assert!(find(&rt, "invite-qr").is_some());
        land(&mut rt, server(event));
        settled(&mut rt);
        assert!(!rt.state.model.issuance().showing_qr);
        assert!(find(&rt, "invite-qr").is_none() && find(&rt, "invite-toggle-qr").is_none());
    }

    let mut observer = Opening::new().open().rt;
    let _replies = running(&mut observer);
    crate::testing::access_snapshot(&mut observer);
    crate::testing::pose(&mut observer, "settings-invite-ways");
    land(&mut observer, server(standing(1, InviteState::Standing)));
    observer.update(|w, _| w.model.show_invite_qr(true, w.invite_now()));
    settled(&mut observer);
    assert!(find(&observer, "invite-other").is_some());
    assert!(!observer.state.model.issuance().showing_qr);
    assert!(
        find(&observer, "invite-qr").is_none() && find(&observer, "invite-toggle-qr").is_none()
    );
}

#[test]
fn interactive_receiver_requires_a_fresh_explicit_choice_and_ends_on_close() {
    use shaman_client_model::interactive::Start;
    for platform in Platform::ALL {
        let (mut rt, mut replies) = attached_window(platform);
        rt.update(|w, _| crate::invite::pose_discovery(w, false));
        settled(&mut rt);
        let key = "interactive-receive-https://home.example";
        assert!(find(&rt, key).is_none());
        land(&mut rt, settings_as(|s| s.interactive_pairing = true));
        settled(&mut rt);
        assert!(
            !asked(&mut replies)
                .iter()
                .any(|a| matches!(a, Ask::Runtime(RuntimeRequest::Interactive(_))))
        );
        land(&mut rt, server(ManagedEvent::InteractiveBusy(true)));
        settled(&mut rt);
        assert!(find(&rt, key).is_none());
        assert!(find(&rt, "invite-retry").is_some());
        let status = element(&rt, "interactive-receive-status");
        assert_eq!(status.role, "status");
        assert_eq!(
            status.label.as_deref(),
            Some(shaman_client_model::interactive::BUSY)
        );
        land(&mut rt, server(ManagedEvent::InteractiveBusy(false)));
        settled(&mut rt);
        let control = element(&rt, key);
        assert_eq!(control.role, "button");
        assert_eq!(
            control.label.as_deref(),
            Some("Pair interactively via https://home.example")
        );
        press(&mut rt, key);
        settled(&mut rt);
        let request = asked(&mut replies)
            .into_iter()
            .find_map(|a| match a {
                Ask::Runtime(RuntimeRequest::Interactive(Start::Receive(r))) => Some(r),
                _ => None,
            })
            .expect("explicit start");
        assert_eq!(request.expected_serving_pin, "42".repeat(32));
        assert_eq!(request.selected_relay, "https://home.example");
        let end = element(&rt, "interactive-receive-end");
        assert_eq!(end.role, "button");
        assert_eq!(end.label.as_deref(), Some("Cancel attempt"));
        rt.update(|_, tx| tx.focus_when_shown("invite-retry", true));
        settled(&mut rt);
        assert!(rt.state.interactive.is_some());
        rt.update(|w, _| w.close_invite());
        settled(&mut rt);
        assert!(asked(&mut replies).iter().any(|a| {
            matches!(a, Ask::Runtime(RuntimeRequest::EndInteractive(id)) if *id == request.owner_id)
        }));
        assert!(rt.state.interactive.is_none());
    }
}

#[test]
fn interactive_sender_hides_the_live_copy_until_the_owner_ends_the_attempt() {
    use shaman_client_model::interactive::Start;
    use shaman_protocol::{IssueInviteRequest, IssuedInvite, Way};
    for platform in Platform::ALL {
        let (mut rt, mut replies) = attached_window(platform);
        crate::testing::pose(&mut rt, "settings-invite-ways");
        land(
            &mut rt,
            settings_as(|s| {
                s.serving.enabled = true;
                s.interactive_pairing = true;
            }),
        );
        rt.update(|w, _| {
            let id = uuid::Uuid::new_v4();
            let ways = vec![
                Way::Relay("https://home.example".into()),
                Way::Relay("https://office.example".into()),
            ];
            let expires_at = w.invite_now() + std::time::Duration::from_secs(120);
            assert!(
                w.model
                    .track_issuance(id, &IssueInviteRequest::offering(ways.clone()))
            );
            assert!(w.model.finish_issuance(
                id,
                Ok(IssuedInvite {
                    direct: vec![],
                    invite: "private".into(),
                    serial: 7,
                    expires_at,
                    ways
                })
            ));
            w.model.reveal_invite(true);
        });
        settled(&mut rt);
        assert!(find(&rt, "invite-secret").is_some());
        activate_invite(&mut rt, "invite-toggle-qr");
        invite_accessible(&rt, "invite-qr", "image", "One-use invite QR code");
        scroll_list_to(&mut rt, "interactive-send");
        let send = element(&rt, "interactive-send");
        assert_eq!(send.role, "button");
        assert_eq!(send.label.as_deref(), Some("Pair interactively"));
        press(&mut rt, "interactive-send");
        settled(&mut rt);
        assert!(find(&rt, "invite-secret").is_none());
        assert!(find(&rt, "invite-qr").is_none());
        assert!(find(&rt, "invite-toggle-qr").is_none());
        assert!(find(&rt, "invite-copy").is_none());
        assert!(asked(&mut replies).iter().any(|a| {
            matches!(a, Ask::Runtime(RuntimeRequest::Interactive(Start::Send(r)))
                if r.offered_relays == ["https://home.example","https://office.example"])
        }));
        scroll_list_to(&mut rt, "interactive-send-end");
        press(&mut rt, "interactive-send-end");
        settled(&mut rt);
        invite_accessible(&rt, "invite-toggle-qr", "button", "Show QR code");
        assert!(find(&rt, "invite-copy").is_some());
        assert!(find(&rt, "invite-secret").is_none());
        assert!(find(&rt, "invite-qr").is_none());
    }
}

#[test]
fn interactive_receiver_chooses_another_relay_without_moving_to_a_namesake() {
    use shaman_client_model::interactive::{NO_WAITING, Start, Update};
    use shaman_protocol::interactive_pairing::{
        InteractiveLaptopCloseReason, InteractiveLaptopState,
    };
    for platform in Platform::ALL {
        let (mut rt, mut replies) = attached_window(platform);
        crate::testing::pose(&mut rt, "interactive-receive-ready");
        settled(&mut rt);
        let pin = "42".repeat(32);
        let target = format!("candidate-select-{pin}");
        for relay in ["home", "office"] {
            let button = element(&rt, &format!("interactive-receive-https://{relay}.example"));
            assert_eq!(button.role, "button");
            assert_eq!(
                button.label,
                Some(format!("Pair interactively via https://{relay}.example"))
            );
        }
        press(&mut rt, "interactive-receive-https://office.example");
        settled(&mut rt);
        let request = asked(&mut replies)
            .into_iter()
            .find_map(|a| match a {
                Ask::Runtime(RuntimeRequest::Interactive(Start::Receive(r))) => Some(r),
                _ => None,
            })
            .expect("one explicit request");
        assert_eq!(request.expected_serving_pin, pin);
        assert_eq!(request.selected_relay, "https://office.example");
        crate::testing::hand(
            &mut rt,
            RuntimeEvent::Interactive(
                request.owner_id,
                Update::Receiving(InteractiveLaptopState::Closed {
                    reason: InteractiveLaptopCloseReason::HandshakeFailed,
                }),
            ),
        );
        settled(&mut rt);
        let retry = element(&rt, "interactive-receive-end");
        assert_eq!(retry.role, "button");
        assert_eq!(retry.label.as_deref(), Some("Choose another relay"));
        assert!(find(&rt, "invite-retry").is_some());
        press(&mut rt, "interactive-receive-end");
        settled(&mut rt);
        assert_eq!(focused(&rt).as_deref(), Some(target.as_str()));
        assert!(
            !asked(&mut replies)
                .iter()
                .any(|a| matches!(a, Ask::Runtime(RuntimeRequest::Interactive(_))))
        );
        rt.update(|w, _| w.model.discovery.select(&"ab".repeat(32)));
        settled(&mut rt);
        assert_eq!(text_of(&rt, "interactive-receive-status"), NO_WAITING);
        assert!(find(&rt, "interactive-receive-https://office.example").is_none());
    }
}

#[test]
fn interactive_scenes_hide_the_copy_and_clear_on_escape_disable_expiry_or_disconnect() {
    for platform in Platform::ALL {
        for scene in [
            "interactive-send-ready",
            "interactive-sending",
            "interactive-receiving",
            "interactive-busy",
        ] {
            let (mut rt, _replies) = attached_window(platform);
            let now = std::rc::Rc::new(std::cell::Cell::new(crate::testing::NOW));
            rt.update(|w, _| w.session_clock = crate::window::SessionClock::at(now.clone()));
            crate::testing::pose(&mut rt, scene);
            rt.update(|w, _| w.platform = platform);
            settled(&mut rt);
            match scene {
                "interactive-send-ready" => {
                    assert!(find(&rt, "invite-copy").is_some());
                    scroll_list_to(&mut rt, "interactive-send");
                    press(&mut rt, "interactive-send");
                    settled(&mut rt);
                    send_key(&mut rt, Key::Escape, BARE);
                    settled(&mut rt);
                    assert!(rt.state.interactive.is_none());
                    assert!(find(&rt, "invite-copy").is_some());
                }
                "interactive-sending" => {
                    assert!(
                        find(&rt, "invite-copy").is_none() && find(&rt, "invite-secret").is_none()
                    );
                    assert!(find(&rt, "invite-time").is_some());
                    let end = element(&rt, "interactive-send-end");
                    assert_eq!(end.role, "button");
                    assert_eq!(end.label.as_deref(), Some("Cancel attempt"));
                    now.set(crate::testing::NOW + 601_000);
                    rt.frame(1.1);
                    settled(&mut rt);
                    assert!(rt.state.interactive.is_none());
                }
                "interactive-receiving" => {
                    assert!(rt.state.interactive.is_some());
                    land(&mut rt, settings_as(|s| s.interactive_pairing = false));
                    settled(&mut rt);
                    assert!(rt.state.interactive.is_none());
                    assert!(find(&rt, "invite-retry").is_some());
                }
                _ => {
                    assert_eq!(
                        text_of(&rt, "interactive-receive-status"),
                        shaman_client_model::interactive::BUSY
                    );
                    assert!(find(&rt, "interactive-receive-end").is_none());
                }
            }
        }
        let (mut rt, _replies) = attached_window(platform);
        crate::testing::pose(&mut rt, "interactive-sending");
        assert!(rt.state.interactive.is_some());
        rt.update(|w, _| w.end_run());
        assert!(rt.state.interactive.is_none());
    }
}

#[test]
fn interactive_sender_requires_an_offered_relay_and_observer_sees_only_busy() {
    for platform in Platform::ALL {
        let (mut rt, _replies) = attached_window(platform);
        crate::testing::pose(&mut rt, "settings-invite-ways");
        land(
            &mut rt,
            settings_as(|s| {
                s.serving.enabled = true;
                s.interactive_pairing = true;
            }),
        );
        rt.update(|w, _| {
            let ways = vec![shaman_protocol::Way::Wsl { port: 8443 }];
            let id = uuid::Uuid::new_v4();
            let expiry = w.invite_now() + std::time::Duration::from_secs(60);
            assert!(w.model.track_issuance(
                id,
                &shaman_protocol::IssueInviteRequest::offering(ways.clone())
            ));
            assert!(w.model.finish_issuance(
                id,
                Ok(shaman_protocol::IssuedInvite {
                    direct: vec![],
                    invite: "private".into(),
                    serial: 1,
                    ways,
                    expires_at: expiry
                })
            ));
        });
        settled(&mut rt);
        assert_eq!(
            text_of(&rt, "interactive-send-status"),
            shaman_client_model::interactive::NO_RELAY
        );
        assert!(find(&rt, "interactive-send").is_none());
        assert!(find(&rt, "invite-copy").is_some());
        land(
            &mut rt,
            server(ManagedEvent::InviteStanding(
                shaman_protocol::InviteStanding {
                    serial: 2,
                    state: shaman_protocol::InviteState::Standing,
                    ..Default::default()
                },
            )),
        );
        land(&mut rt, server(ManagedEvent::InteractiveBusy(true)));
        settled(&mut rt);
        assert!(find(&rt, "invite-copy").is_none() && find(&rt, "interactive-send-end").is_none());
        assert_eq!(
            text_of(&rt, "interactive-send-status"),
            shaman_client_model::interactive::BUSY
        );
    }
}

#[test]
fn interactive_code_controls_require_explicit_submission_and_clear_on_timeout() {
    for platform in Platform::ALL {
        for scene in ["interactive-sender-first", "interactive-recipient-first"] {
            let (mut rt, mut replies) = attached_window(platform);
            let clock = std::rc::Rc::new(std::cell::Cell::new(crate::testing::NOW));
            rt.update(|w, _| w.session_clock = crate::window::SessionClock::at(clock.clone()));
            crate::testing::pose(&mut rt, scene);
            rt.update(|w, tx| {
                w.platform = platform;
                tx.focus_when_shown("interactive-input", true);
            });
            settled(&mut rt);
            assert_eq!(
                text_of(&rt, "interactive-relay"),
                "Relay: https://office.example"
            );
            assert_eq!(
                find(&rt, "interactive-expiry").is_some(),
                scene.contains("recipient")
            );
            let input = element(&rt, "interactive-input");
            assert_eq!(input.role, "textbox");
            assert_eq!(
                input.label.as_deref(),
                Some(if scene.contains("sender") {
                    "Step 2 of 2. Enter the second code from the receiving machine."
                } else {
                    "First verification code"
                })
            );
            let verify = element(&rt, "interactive-verify");
            assert_eq!(verify.role, "button");
            assert_eq!(verify.label.as_deref(), Some("Verify code"));
            assert_eq!(
                find(&rt, "interactive-code").is_some(),
                scene.contains("sender")
            );
            assert_eq!(focused(&rt).as_deref(), Some("interactive-input"));
            send_key(&mut rt, Key::Enter, BARE);
            settled(&mut rt);
            assert_eq!(element(&rt, "interactive-error").role, "alert");
            for c in "k7qf2mxp".chars() {
                send_key(&mut rt, Key::Text(c.to_string()), BARE);
            }
            settled(&mut rt);
            assert_eq!(text_of(&rt, "interactive-input"), "K7QF2MXP");
            assert!(!asked(&mut replies).iter().any(|a| matches!(
                a,
                Ask::Runtime(shaman_client_runtime::RuntimeRequest::VerifyInteractive(_))
            )));
            send_key(&mut rt, Key::Enter, BARE);
            settled(&mut rt);
            assert!(asked(&mut replies).iter().any(|a| matches!(
                a,
                Ask::Runtime(shaman_client_runtime::RuntimeRequest::VerifyInteractive(_))
            )));
            assert!(
                find(&rt, "interactive-input").is_none() && find(&rt, "interactive-code").is_none()
            );
            for (ms, warning) in [(60000, "30"), (80000, "10")] {
                clock.set(crate::testing::NOW + ms - 1);
                rt.frame(1.1);
                settled(&mut rt);
                assert_eq!(
                    text_of(&rt, "interactive-time"),
                    if ms == 60000 { "00:31" } else { "00:11" }
                );
                clock.set(crate::testing::NOW + ms);
                rt.frame(1.1);
                settled(&mut rt);
                assert!(
                    element(&rt, "interactive-warning")
                        .label
                        .unwrap()
                        .starts_with(warning)
                );
            }
            clock.set(crate::testing::NOW + 90000);
            rt.frame(1.1);
            settled(&mut rt);
            assert!(rt.state.interactive.as_ref().unwrap().ended);
            if scene.contains("sender") {
                for (key, label) in [
                    ("interactive-replace", "Create replacement"),
                    ("invite-cancel", "Cancel invite…"),
                    ("interactive-send-end", "Keep invite"),
                ] {
                    let button = element(&rt, key);
                    assert_eq!(button.role, "button");
                    assert_eq!(button.label.as_deref(), Some(label));
                }
            }
        }
    }
}

#[test]
fn interactive_recovery_is_a_choice_and_never_resends_or_revokes_on_its_own() {
    for key in [
        "interactive-replace",
        "invite-cancel",
        "interactive-send-end",
    ] {
        let (mut rt, mut replies) = attached_window(Platform::Windows);
        crate::testing::pose(&mut rt, "interactive-uncertain");
        settled(&mut rt);
        assert!(text_of(&rt, "interactive-send-status").contains("may have received"));
        assert!(
            find(&rt, "interactive-input").is_none() && find(&rt, "interactive-code").is_none()
        );
        scroll_list_to(&mut rt, key);
        press(&mut rt, key);
        settled(&mut rt);
        assert!(rt.state.interactive.is_none());
        assert_eq!(rt.state.model.live_serial(rt.state.invite_now()), Some(1));
        assert!(!rt.state.model.issuance().pending());
        assert!(!asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Interactive(_) | RuntimeRequest::VerifyInteractive(_))
        )));
        match key {
            "interactive-replace" => assert_eq!(
                element(&rt, "invite-create").label.as_deref(),
                Some("Replace invite")
            ),
            "invite-cancel" => {
                assert_eq!(focused(&rt).as_deref(), Some(peers::removal::CANCEL_KEY))
            }
            _ => assert!(find(&rt, "invite-copy").is_some()),
        }
    }
}
#[test]
fn interactive_wrong_code_and_cancel_after_submission_discard_secrets() {
    use shaman_client_model::interactive::Update;
    use shaman_protocol::interactive_pairing::*;
    for release in [true, false] {
        let (mut rt, _replies) = attached_window(Platform::Windows);
        crate::testing::pose(
            &mut rt,
            if release {
                "interactive-submitted"
            } else {
                "interactive-sender-second"
            },
        );
        settled(&mut rt);
        let id = rt.state.interactive.as_ref().unwrap().id;
        if release {
            send_key(&mut rt, Key::Escape, BARE);
        } else {
            crate::testing::hand(
                &mut rt,
                RuntimeEvent::Interactive(
                    id,
                    Update::Sending(InteractiveDesktopState::Closed {
                        reason: InteractiveDesktopCloseReason::WrongCode,
                    }),
                ),
            );
        }
        settled(&mut rt);
        assert!(
            find(&rt, "interactive-code").is_none() && find(&rt, "interactive-input").is_none()
        );
        assert_eq!(find(&rt, "interactive-replace").is_some(), release);
        assert!(
            rt.state
                .model
                .private_invite(rt.state.invite_now())
                .is_some()
        );
        crate::testing::hand(
            &mut rt,
            RuntimeEvent::Interactive(
                id,
                Update::Sending(InteractiveDesktopState::ShowingFirstCode {
                    role: InteractivePairingRole::DesktopServer,
                    selected_relay: "https://office.example".into(),
                    d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                    remaining_ms: 30_000,
                }),
            ),
        );
        settled(&mut rt);
        assert!(find(&rt, "interactive-code").is_none());
    }
}

#[test]
fn interactive_contact_loss_while_sending_keeps_only_the_warning() {
    let (mut rt, _replies) = attached_window(Platform::Windows);
    crate::testing::pose(&mut rt, "interactive-submitted");
    settled(&mut rt);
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
    settled(&mut rt);
    assert!(rt.state.interactive.as_ref().is_some_and(|a| a.uncertain()));
    for key in [
        "interactive-input",
        "interactive-code",
        "interactive-replace",
        "invite-copy",
    ] {
        assert!(find(&rt, key).is_none());
    }
}

#[test]
fn interactive_releasing_retains_warning_across_tabs_and_sent_restores_controls() {
    let (mut rt, _replies) = attached_window(Platform::Windows);
    crate::testing::pose(&mut rt, "interactive-submitted");
    settled(&mut rt);
    for group in [SettingGroup::General, SettingGroup::RemoteAccess] {
        rt.update(move |w, tx| w.show_settings_group(group, true, tx));
        settled(&mut rt);
        assert_eq!(rt.state.settings.group, group);
        assert!(rt.state.interactive.as_ref().is_some_and(|a| a.uncertain()));
    }
    let order = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| {
            matches!(
                k.as_str(),
                "interactive-replace" | "invite-cancel" | "interactive-send-end"
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            "interactive-replace",
            "invite-cancel",
            "interactive-send-end"
        ]
    );
    let (mut rt, _replies) = attached_window(Platform::Windows);
    crate::testing::pose(&mut rt, "interactive-sent");
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, "interactive-send-status"),
        "Invite sent. Continue on the other machine."
    );
    assert!(find(&rt, "invite-copy").is_some());
    assert!(find(&rt, "interactive-retry").is_none());
}
#[test]
fn interactive_retry_starts_a_fresh_owner_on_the_same_relay() {
    use shaman_client_model::interactive::{Start, Update};
    use shaman_protocol::interactive_pairing::*;
    for sending in [true, false] {
        let (mut rt, mut replies) = attached_window(Platform::Windows);
        crate::testing::pose(
            &mut rt,
            if sending {
                "interactive-sending"
            } else {
                "interactive-receiving"
            },
        );
        settled(&mut rt);
        let id = rt.state.interactive.as_ref().unwrap().id;
        let relay = "https://office.example";
        let update = if sending {
            Update::Sending(InteractiveDesktopState::Handshaking {
                role: InteractivePairingRole::DesktopServer,
                selected_relay: relay.into(),
                remaining_ms: 90_000,
            })
        } else {
            Update::Receiving(InteractiveLaptopState::Handshaking {
                role: InteractivePairingRole::LaptopClient,
                selected_relay: relay.into(),
            })
        };
        crate::testing::hand(&mut rt, RuntimeEvent::Interactive(id, update));
        settled(&mut rt);
        assert_eq!(text_of(&rt, "interactive-relay"), format!("Relay: {relay}"));
        let close = if sending {
            Update::Sending(InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::WrongCode,
            })
        } else {
            Update::Receiving(InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::WrongCode,
            })
        };
        crate::testing::hand(&mut rt, RuntimeEvent::Interactive(id, close));
        settled(&mut rt);
        let retry = element(&rt, "interactive-retry");
        assert_eq!(retry.role, "button");
        assert_eq!(
            retry.label.as_deref(),
            Some(if sending {
                "Start new attempt"
            } else {
                "Try again"
            })
        );
        if sending {
            scroll_list_to(&mut rt, "interactive-retry");
        }
        press(&mut rt, "interactive-retry");
        settled(&mut rt);
        let start = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::Interactive(start)) => Some(start),
                _ => None,
            })
            .unwrap();
        assert_ne!(start.owner(), id);
        if let Start::Receive(r) = start {
            assert_eq!(r.selected_relay, relay);
        }
    }
}

mod exchange_matrix {
    use super::*;
    use shaman::tui::{
        Application, ApplicationEvent as Event, ApplicationTransition as Transition, CommandId,
        SemanticCommandId as Id,
    };
    use shaman_client_model::{
        discovery::{Answer, LoginSnapshot},
        interactive::Update,
        invite::{Review, decode},
    };
    use shaman_protocol::{
        InviteText, Relay, RelayListing, RelayMachine, RelayMachines, RelayMachinesAnswer,
        RelayState, Way, interactive_pairing::*,
    };
    use uuid::Uuid;
    const RELAY: &str = "https://office.example";

    fn command(app: &mut Application, id: Id) -> Transition {
        app.handle_event(Event::Command(CommandId::InvokeSemantic(id)))
            .unwrap()
    }
    fn terminal(sending: bool, now: std::time::Instant) -> (Application, Uuid) {
        let mut app = Application::default()
            .with_session_clock(|| shaman_protocol::SessionTimestamp(crate::testing::NOW));
        app.set_interactive_now_for_tests(now);
        for event in [
            ManagedEvent::Peers(vec![]),
            ManagedEvent::Remotes(vec![]),
            fixtures::identity_standing(),
            fixtures::settings_pushed(|s| {
                s.interactive_pairing = true;
                s.serving.enabled = true;
                s.serving.port = 7777;
            }),
        ] {
            app.handle_event(Event::Managed(event)).unwrap();
        }
        let owner = if sending {
            app.handle_event(Event::Managed(ManagedEvent::ServingListener(
                shaman_protocol::ListenerState::Open {
                    address: "[::]:7777".parse().unwrap(),
                },
                true,
            )))
            .unwrap();
            app.handle_event(Event::Managed(ManagedEvent::Relays(RelayListing {
                instance: Uuid::new_v4(),
                revision: 1,
                relays: vec![Relay {
                    address: RELAY.into(),
                    state: RelayState::LoggedIn,
                    unreachable: None,
                    account: None,
                    login: None,
                    serve_through: true,
                    login_needed_notice: None,
                    pinned_in: None,
                }],
            })))
            .unwrap();
            command(&mut app, Id::ServeOpen);
            let mut start = command(&mut app, Id::ServeIssueInvite);
            if start == Transition::Continue {
                start = command(&mut app, Id::ServeConfirm);
            }
            let Transition::BeginServing { request, .. } = start else {
                panic!("prepare")
            };
            app.handle_event(Event::ServingPrepared {
                request,
                candidates: vec![],
                addresses_unavailable: None,
            })
            .unwrap();
            let Transition::IssueInvite { request, .. } = command(&mut app, Id::ServeConfirm)
            else {
                panic!("issue")
            };
            app.handle_event(Event::InviteIssued {
                request,
                invite: shaman_protocol::IssuedInvite {
                    direct: vec![],
                    expires_at: std::time::SystemTime::UNIX_EPOCH
                        + std::time::Duration::from_millis(crate::testing::NOW + 600_000),
                    invite: InviteText(crate::invite::example_with_ways(vec![Way::Relay(
                        RELAY.into(),
                    )])),
                    ways: vec![Way::Relay(RELAY.into())],
                    serial: 1,
                },
            })
            .unwrap();
            let Transition::OpenInteractiveDesktop(r) = command(&mut app, Id::ServeInteractivePair)
            else {
                panic!("sender")
            };
            r.owner_id
        } else {
            let Transition::BeginPairing(id) = command(&mut app, Id::PairOpen) else {
                panic!("discovery")
            };
            app.handle_event(Event::Discovery(
                id,
                Answer::Listing(LoginSnapshot::logged_in(vec![RELAY.into()])),
            ))
            .unwrap();
            app.handle_event(Event::Discovery(
                id,
                Answer::Report(RelayMachines {
                    address: RELAY.into(),
                    answer: RelayMachinesAnswer::Listed {
                        machines: vec![RelayMachine {
                            fingerprint: "42".repeat(32),
                            hostname: "Studio".into(),
                            waiting: true,
                            remote: None,
                        }],
                        cut_short: false,
                    },
                }),
            ))
            .unwrap();
            command(&mut app, Id::ConnectNext);
            let Transition::StartInteractiveLaptop(r) = command(&mut app, Id::ConnectConfirm)
            else {
                panic!("recipient")
            };
            r.owner_id
        };
        (app, owner)
    }
    fn screen(app: &Application) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        terminal.draw(|frame| app.render(frame)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }
    fn window(scene: &str) -> (Runtime<Window>, Replies<Desktop>) {
        let (mut rt, replies) = attached_window(Platform::ALL[0]);
        rt.update(|w, _| {
            w.session_clock = crate::window::SessionClock::at(std::rc::Rc::new(
                std::cell::Cell::new(crate::testing::NOW),
            ))
        });
        crate::testing::pose(&mut rt, scene);
        rt.update(|_, tx| tx.focus_when_shown("interactive-input", true));
        settled(&mut rt);
        (rt, replies)
    }
    fn enter(
        rt: &mut Runtime<Window>,
        replies: &mut Replies<Desktop>,
        code: &str,
    ) -> SubmitInteractiveCodeRequest {
        assert_eq!(focused(rt).as_deref(), Some("interactive-input"));
        for c in code.chars() {
            send_char(rt, c, BARE);
        }
        assert_eq!(
            text_of(rt, "interactive-input").len(),
            code.len(),
            "{:?}",
            focused(rt)
        );
        send_key(rt, Key::Enter, BARE);
        settled(rt);
        asked(replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::VerifyInteractive(r)) => Some(r),
                _ => None,
            })
            .expect("submitted code")
    }

    #[test]
    fn interactive_all_client_combinations_stop_at_offline_review() {
        let now = std::time::Instant::now();
        for sender_window in [false, true] {
            for receiver_window in [false, true] {
                let mut sender = sender_window.then(|| window("interactive-sender-first"));
                let mut receiver = receiver_window.then(|| window("interactive-recipient-first"));
                let mut sending = (!sender_window).then(|| terminal(true, now));
                let mut receiving = (!receiver_window).then(|| terminal(false, now));
                let first = if let Some((rt, _)) = &sender {
                    let code = element(rt, "interactive-code");
                    assert_eq!(code.role, "text");
                    assert_eq!(code.label.as_deref(), Some("K 7 Q F 2 M X P"));
                    text_of(rt, "interactive-code")
                } else {
                    let (app, id) = sending.as_mut().unwrap();
                    app.handle_event(Event::InteractiveDesktopUpdated {
                        owner_id: *id,
                        state: InteractiveDesktopState::ShowingFirstCode {
                            role: InteractivePairingRole::DesktopServer,
                            selected_relay: RELAY.into(),
                            remaining_ms: 90_000,
                            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                        },
                    })
                    .unwrap();
                    assert!(screen(app).contains("K7QF-2MXP"));
                    "K7QF-2MXP".into()
                };
                let check = if let Some((rt, replies)) = &mut receiver {
                    assert!(find(rt, "interactive-code").is_none());
                    enter(rt, replies, &first)
                } else {
                    let (app, id) = receiving.as_mut().unwrap();
                    app.handle_event(Event::InteractiveLaptopUpdated {
                        owner_id: *id,
                        state: InteractiveLaptopState::AwaitingFirstCode {
                            role: InteractivePairingRole::LaptopClient,
                            selected_relay: RELAY.into(),
                            remaining_ms: 120_000,
                        },
                    })
                    .unwrap();
                    assert!(!screen(app).contains("WXYZ-2345"));
                    app.handle_event(Event::Command(CommandId::InsertConnectText(first)))
                        .unwrap();
                    let Transition::SubmitInteractiveLaptopCode(r) =
                        command(app, Id::VerifyInteractiveCode)
                    else {
                        panic!("first code")
                    };
                    r
                };
                assert_eq!(check.code.canonical(), "K7QF2MXP");
                let show = InteractiveLaptopState::ShowingSecondCode {
                    role: InteractivePairingRole::LaptopClient,
                    selected_relay: RELAY.into(),
                    remaining_ms: 100_000,
                    l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
                };
                let second = if let Some((rt, _)) = &mut receiver {
                    crate::testing::hand(
                        rt,
                        RuntimeEvent::Interactive(check.owner_id, Update::Receiving(show)),
                    );
                    settled(rt);
                    assert_eq!(
                        element(rt, "interactive-code").label.as_deref(),
                        Some("W X Y Z 2 3 4 5")
                    );
                    text_of(rt, "interactive-code")
                } else {
                    let (app, id) = receiving.as_mut().unwrap();
                    app.handle_event(Event::InteractiveLaptopUpdated {
                        owner_id: *id,
                        state: show,
                    })
                    .unwrap();
                    assert!(screen(app).contains("WXYZ-2345"));
                    "WXYZ-2345".into()
                };
                let release = if let Some((rt, replies)) = &mut sender {
                    enter(rt, replies, &second)
                } else {
                    let (app, _) = sending.as_mut().unwrap();
                    app.handle_event(Event::Command(CommandId::InsertServeInteractiveText(
                        second,
                    )))
                    .unwrap();
                    let Transition::SubmitInteractiveDesktopCode(r) =
                        command(app, Id::VerifyInteractiveCode)
                    else {
                        panic!("second code")
                    };
                    assert!(!screen(app).contains("K7QF-2MXP"));
                    r
                };
                assert_eq!(release.code.canonical(), "WXYZ2345");
                let done = InteractiveDesktopState::Closed {
                    reason: InteractiveDesktopCloseReason::Delivered,
                };
                if let Some((rt, _)) = &mut sender {
                    crate::testing::hand(
                        rt,
                        RuntimeEvent::Interactive(release.owner_id, Update::Sending(done)),
                    );
                    settled(rt);
                    assert!(find(rt, "interactive-code").is_none());
                } else {
                    let (app, id) = sending.as_mut().unwrap();
                    app.handle_event(Event::InteractiveDesktopUpdated {
                        owner_id: *id,
                        state: done,
                    })
                    .unwrap();
                }
                let raw = crate::invite::example_with_ways(vec![Way::Relay(RELAY.into())]);
                let state = InteractiveLaptopState::Delivered {
                    preview: decode(&raw).unwrap(),
                    invite: InviteText(raw),
                    selected_relay: RELAY.into(),
                };
                if let Some((rt, replies)) = &mut receiver {
                    crate::testing::hand(
                        rt,
                        RuntimeEvent::Interactive(check.owner_id, Update::Receiving(state)),
                    );
                    settled(rt);
                    assert!(
                        rt.state.interactive.is_none() && find(rt, "interactive-code").is_none()
                    );
                    assert!(matches!(
                        rt.state.model.invite_review(),
                        Some(Review::Ready { .. })
                    ));
                    assert!(!rt.state.model.verification_open());
                    assert!(
                        !asked(replies)
                            .iter()
                            .any(|a| matches!(a, Ask::Runtime(RuntimeRequest::VerifyInvite(_))))
                    );
                } else {
                    let (app, id) = receiving.as_mut().unwrap();
                    assert_eq!(
                        app.handle_event(Event::InteractiveLaptopUpdated {
                            owner_id: *id,
                            state
                        })
                        .unwrap(),
                        Transition::Continue
                    );
                    let shown = screen(app);
                    assert!(shown.contains(&"42".repeat(32)) && !shown.contains("WXYZ-2345"));
                }
            }
        }
    }
}
