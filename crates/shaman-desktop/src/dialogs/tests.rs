//! Headless tests for Rename, Delete, and Icon Picker dialogs and every entry point (issue #884, spec E17).

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::sidebar::words;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    MAX_TITLE_CHARS, Outlook, SessionErrorCode, SessionReference, SessionTimestamp,
    SessionWorkingChanged,
};

use crate::platform::Platform;
use crate::run::Desktop;
use crate::sessions::key_of;
use crate::testing::{Opening, asked, element, find, hand, pose, press, running, text_of};
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn primary_mods(platform: Platform) -> Mods {
    Mods {
        ctrl: platform != Platform::Mac,
        cmd: platform == Platform::Mac,
        ..BARE
    }
}

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("no element keyed {key:?}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(rt);
}

fn running_posed(name: &str, platform: Platform) -> (Runtime<Window>, Replies<Desktop>) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    pose(&mut rt, name);
    rt.update(move |w, _| w.platform = platform);
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies)
}

fn active_rows(rt: &Runtime<Window>) -> Vec<SessionReference> {
    let settlement = rt.state.settlement();
    rt.state
        .model
        .sidebar()
        .active(settlement)
        .iter()
        .map(|row| row.reference().clone())
        .collect()
}

fn is_disabled(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .is_some_and(|(_, node)| node.is_disabled())
}

// ---- Rename dialog ----

#[test]
fn rename_opens_from_row_menu_band_title_palette_and_slash_command() {
    // 1. Row menu on a non-open row.
    let (mut rt, mut replies) = running_posed("sidebar-detailed", Platform::Mac);
    let second = active_rows(&rt)[1].clone();
    secondary_press(&mut rt, &key_of(&second));
    press(&mut rt, "row-menu-rename");
    settle(&mut rt);
    assert!(find(&rt, "rename-dialog").is_some());
    assert_eq!(rt.state.dialogs.rename.session(), Some(&second));
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::AskTitleProposalOffer { session, .. })
                if *session == second
        )),
        "opening Rename asks the Session's Origin whether it offers title derivation"
    );
    // Esc cancels and restores focus to composer.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, "rename-dialog").is_none());
    assert!(rt.state.composer.focused);

    // 2. Press on band's Title opens Rename for the open Session.
    let open = rt.state.model.open().reference().cloned().unwrap();
    press(&mut rt, "band-title");
    settle(&mut rt);
    assert!(find(&rt, "rename-dialog").is_some());
    assert_eq!(rt.state.dialogs.rename.session(), Some(&open));
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, "rename-dialog").is_none());

    // 3. Command Palette opens Rename for the open Session.
    rt.update(|w, _| {
        w.open_palette();
    });
    settle(&mut rt);
    press(
        &mut rt,
        &crate::palette::palette_row_key(SemanticCommandId::SessionRename),
    );
    settle(&mut rt);
    assert!(find(&rt, "rename-dialog").is_some());
    assert_eq!(rt.state.dialogs.rename.session(), Some(&open));
    send_key(&mut rt, Key::Escape, BARE);

    // 4. `/rename <text>` fitting the limit sets the Title directly with no dialog.
    let _ = asked(&mut replies);
    rt.update(|w, tx| {
        w.composer.text = "/rename Direct title".to_owned();
        w.composed();
        w.submit_tx(shaman_protocol::PromptDelivery::Steer, tx);
    });
    settle(&mut rt);
    assert!(find(&rt, "rename-dialog").is_none());
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::SetSessionTitle { session, title })
            if *session == open && title == "Direct title"
    )));
}

#[test]
fn rename_return_saves_esc_cancels_derive_uses_primary_g_and_failure_stays_inside() {
    for platform in [Platform::Mac, Platform::Windows] {
        let (mut rt, mut replies) = running_posed("sidebar-detailed", platform);
        let open = rt.state.model.open().reference().cloned().unwrap();
        press(&mut rt, "band-title");
        settle(&mut rt);
        let opening_id = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::AskTitleProposalOffer { opening_id, .. }) => {
                    Some(opening_id)
                }
                _ => None,
            })
            .expect("offer check asked");
        // Derive button is hidden until Origin confirms.
        assert!(find(&rt, "rename-dialog-derive").is_none());
        hand(
            &mut rt,
            RuntimeEvent::TitleProposalOffered {
                opening_id,
                offered: true,
            },
        );
        settle(&mut rt);
        assert!(find(&rt, "rename-dialog-derive").is_some());

        // ⌘G / Ctrl+G derives a Title.
        send_key(&mut rt, Key::Text("g".to_owned()), primary_mods(platform));
        let request_id = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::ProposeSessionTitle { request_id, .. }) => {
                    Some(request_id)
                }
                _ => None,
            })
            .expect("derivation requested on primary+G");
        assert!(find(&rt, "rename-dialog-deriving").is_some());

        // Derivation answer fills the field.
        hand(
            &mut rt,
            RuntimeEvent::TitleProposed {
                request_id,
                result: Ok("Derived summary title".to_owned()),
            },
        );
        settle(&mut rt);
        assert_eq!(rt.state.dialogs.rename_edit.text, "Derived summary title");
        assert_eq!(
            text_of(&rt, "rename-dialog-count"),
            format!("21/{MAX_TITLE_CHARS}")
        );

        // Return saves.
        send_key(&mut rt, Key::Enter, BARE);
        assert!(asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::SetSessionTitle { session, title })
                if *session == open && title == "Derived summary title"
        )));

        // Save failure is said inside the dialog and keeps it open.
        hand(
            &mut rt,
            RuntimeEvent::SessionTitleSetFailed {
                session: open.clone(),
                error: "Title rejected by server".to_owned(),
            },
        );
        settle(&mut rt);
        assert!(find(&rt, "rename-dialog").is_some());
        assert_eq!(
            text_of(&rt, "rename-dialog-error"),
            "Title rejected by server"
        );

        // Saving again and succeeding closes the dialog and restores composer focus.
        send_key(&mut rt, Key::Enter, BARE);
        let _ = asked(&mut replies);
        hand(
            &mut rt,
            RuntimeEvent::SessionTitleSaved {
                session: open.clone(),
            },
        );
        settle(&mut rt);
        assert!(find(&rt, "rename-dialog").is_none());
        assert!(rt.state.composer.focused);
    }
}

// ---- Delete dialog & Working Session refusal ----

#[test]
fn delete_opens_from_row_menu_primary_d_and_palette_with_keys_starting_on_cancel() {
    for platform in [Platform::Mac, Platform::Windows] {
        let (mut rt, mut replies) = running_posed("sidebar-detailed", platform);
        let idle = active_rows(&rt)[1].clone();

        // 1. From row menu.
        secondary_press(&mut rt, &key_of(&idle));
        press(&mut rt, "row-menu-delete");
        settle(&mut rt);
        assert!(find(&rt, "delete-dialog").is_some());
        assert!(
            text_of(&rt, "delete-dialog-prompt").contains(crate::scenes::SIDEBAR_ACTIVE[1].0),
            "dialog names the Session by its Title"
        );
        assert_eq!(
            element(&rt, "delete-dialog-cancel").label.as_deref(),
            Some("Cancel")
        );
        assert_eq!(
            element(&rt, "delete-dialog-confirm").label.as_deref(),
            Some("Delete")
        );

        // Keys start on "Cancel": pressing Return immediately cancels without deleting!
        send_key(&mut rt, Key::Enter, BARE);
        assert!(
            find(&rt, "delete-dialog").is_none(),
            "Return on opening presses Cancel, not Delete"
        );
        assert!(asked(&mut replies).is_empty(), "nothing deleted");

        // 2. From ⌘D / Ctrl+D on a highlighted Sidebar row.
        rt.update({
            let idle = idle.clone();
            move |w, tx| {
                w.switch_session(tx);
                w.sidebar.highlighted = Some(crate::sessions::SidebarItem::Session(idle));
            }
        });
        settle(&mut rt);
        send_key(&mut rt, Key::Text("d".to_owned()), primary_mods(platform));
        assert!(find(&rt, "delete-dialog").is_some());

        // Tab moves focus from Cancel to Delete; Return then confirms deletion.
        send_key(&mut rt, Key::Tab, BARE);
        send_key(&mut rt, Key::Enter, BARE);
        assert!(
            asked(&mut replies).iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::DeleteSession { session }) if *session == idle
            )),
            "Tab + Return confirms Delete"
        );
        hand(&mut rt, RuntimeEvent::SessionDeleted { session: idle });
        settle(&mut rt);
        assert!(find(&rt, "delete-dialog").is_none());

        // 3. From the Command Palette on an open idle Session.
        let idle_open = active_rows(&rt)[4].clone();
        rt.update({
            let idle_open = idle_open.clone();
            move |w, _| {
                let mut sess = crate::fixtures::session();
                sess.id = idle_open.session_id;
                let mut snap = crate::fixtures::snapshot(&sess, "Idle open session");
                snap.session.status = shaman_protocol::SessionStatus::Idle;
                crate::fixtures::open(w, snap);
                w.open_palette();
            }
        });
        settle(&mut rt);
        press(
            &mut rt,
            &crate::palette::palette_row_key(SemanticCommandId::SessionDelete),
        );
        settle(&mut rt);
        assert!(find(&rt, "delete-dialog").is_some());
        assert!(text_of(&rt, "delete-dialog-prompt").contains("Idle open session"));
        send_key(&mut rt, Key::Escape, BARE);
        assert!(find(&rt, "delete-dialog").is_none());
    }
}

#[test]
fn working_session_delete_is_dimmed_with_reason_and_dialog_never_opens() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed", Platform::Mac);
    // Row 0 in sidebar-detailed is Working.
    let working = active_rows(&rt)[0].clone();
    secondary_press(&mut rt, &key_of(&working));
    assert!(is_disabled(&rt, "row-menu-delete"));
    assert!(
        text_of(&rt, "row-menu-delete").contains("Stop this session before deleting it"),
        "dimmed menu item shows its reason: {}",
        text_of(&rt, "row-menu-delete")
    );
    press(&mut rt, "row-menu-delete");
    settle(&mut rt);
    assert!(
        find(&rt, "delete-dialog").is_none(),
        "Delete dialog never opens on a Working Session"
    );

    // ⌘D on highlighted Working row refuses without opening the dialog.
    rt.update({
        let working = working.clone();
        move |w, tx| {
            w.sidebar.menu = None;
            w.switch_session(tx);
            w.sidebar.highlighted = Some(crate::sessions::SidebarItem::Session(working));
        }
    });
    settle(&mut rt);
    send_key(
        &mut rt,
        Key::Text("d".to_owned()),
        primary_mods(Platform::Mac),
    );
    assert!(find(&rt, "delete-dialog").is_none());
    assert!(asked(&mut replies).is_empty());
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Stop this session before deleting it"
    );
}

#[test]
fn session_beginning_to_work_while_delete_dialog_stands_says_refusal_and_stays_open() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed", Platform::Mac);
    let target = active_rows(&rt)[1].clone();
    secondary_press(&mut rt, &key_of(&target));
    press(&mut rt, "row-menu-delete");
    settle(&mut rt);
    assert!(find(&rt, "delete-dialog").is_some());
    assert!(find(&rt, "delete-dialog-error").is_none());

    // 1. Live catalog event marks the Session Working while the dialog stands open.
    rt.update({
        let target = target.clone();
        move |w, _| {
            w.model.sidebar_mut().take_catalog_event(
                &target.origin,
                &ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                    session_id: target.session_id,
                    working_since: Some(SessionTimestamp(999)),
                }),
                true,
            );
        }
    });
    settle(&mut rt);
    assert!(find(&rt, "delete-dialog").is_some(), "dialog stays open");
    assert_eq!(
        text_of(&rt, "delete-dialog-error"),
        "Stop this session before deleting it"
    );
    assert!(is_disabled(&rt, "delete-dialog-confirm"));

    // 2. Also verify Server refusal (`WorkingSession`) keeps dialog open with the refusal line.
    rt.update({
        let target = target.clone();
        move |w, _| {
            w.model.sidebar_mut().take_catalog_event(
                &target.origin,
                &ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
                    session_id: target.session_id,
                    working_since: None,
                }),
                true,
            );
            w.confirm_delete_dialog();
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);
    hand(
        &mut rt,
        RuntimeEvent::SessionDeletionFailed {
            session: target,
            code: Some(SessionErrorCode::WorkingSession),
            error: "A Working Session or Subagent cannot be deleted".to_owned(),
        },
    );
    settle(&mut rt);
    assert!(find(&rt, "delete-dialog").is_some());
    assert_eq!(
        text_of(&rt, "delete-dialog-error"),
        "Stop this session before deleting it"
    );
}

// ---- Icon Picker, Workspace Picker secondary press, and Icons always drawn ----

#[test]
fn icon_picker_opens_from_row_menu_and_band_icon_filters_and_chooses() {
    let (mut rt, mut replies) = running_posed("sidebar-detailed", Platform::Mac);
    let second = active_rows(&rt)[1].clone();

    // 1. From row menu.
    secondary_press(&mut rt, &key_of(&second));
    press(&mut rt, "row-menu-icon");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_some());
    assert!(find(&rt, "icon-picker-group-subject").is_some());
    assert!(find(&rt, "icon-picker-group-technology").is_some());
    let first_name = shaman_icons::entries()[0].name;
    assert_eq!(text_of(&rt, "icon-picker-focused-name"), first_name);

    // ArrowRight steps focus and updates the name beneath.
    send_key(&mut rt, Key::Right, BARE);
    let second_name = shaman_icons::entries()[1].name;
    assert_eq!(text_of(&rt, "icon-picker-focused-name"), second_name);

    // Search narrows and Return chooses.
    rt.paste("rust");
    settle(&mut rt);
    assert_eq!(text_of(&rt, "icon-picker-focused-name"), "dev-rust");
    send_key(&mut rt, Key::Enter, BARE);
    assert!(find(&rt, "icon-picker-dialog").is_none());
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::SetSessionIcon { session, icon })
            if *session == second && icon == "dev-rust"
    )));

    // 2. From pressing the band's Icon (open Session with an Icon in the band).
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let open = rt.state.model.open().reference().cloned().unwrap();
    press(&mut rt, "band-icon");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_some());
    press(&mut rt, &crate::dialogs::icon::cell_key("md-bug"));
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_none());
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::SetSessionIcon { session, icon })
            if *session == open && icon == "md-bug"
    )));
}

#[test]
fn workspace_picker_secondary_press_offers_choose_icon_and_edit_description() {
    let (mut rt, mut replies) = running_posed("workspace-picker", Platform::Mac);

    secondary_press(&mut rt, "workspace-picker-row-1");
    let (_, workspace_id) = rt
        .state
        .model
        .workspace_picker()
        .selected_target()
        .expect("secondary-pressed Workspace row is selected");
    assert_eq!(
        element(&rt, "workspace-row-menu-icon").label.as_deref(),
        Some("Choose icon")
    );
    assert_eq!(
        element(&rt, "workspace-row-menu-describe").label.as_deref(),
        Some("Edit description")
    );

    press(&mut rt, "workspace-row-menu-icon");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_some());
    assert!(
        find(&rt, "workspace-picker-dialog").is_none(),
        "Workspace Picker steps aside while Icon Picker stands"
    );

    // Choosing an icon sends SetWorkspaceIcon and steps back to Workspace Picker.
    press(&mut rt, &crate::dialogs::icon::cell_key("md-flask"));
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_none());
    assert!(
        find(&rt, "workspace-picker-dialog").is_some(),
        "Workspace Picker returns after choosing"
    );
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::SetWorkspaceIcon {
                origin: Outlook::Local,
                workspace_id: id,
                icon,
            }) if id == &workspace_id && icon == "md-flask"
        )),
        "expected SetWorkspaceIcon for {workspace_id:?}, got: {asks:?}"
    );
}

#[test]
fn app_always_draws_icons_even_when_tui_show_icons_setting_is_off() {
    let (mut rt, _) = running_posed("mac", Platform::Mac);
    rt.update(|w, _| {
        let _ = w.model.apply(crate::fixtures::settings_event(|settings| {
            settings.appearance.show_icons = false;
        }));
    });
    settle(&mut rt);

    // Band Icon still stands and opens the Icon Picker.
    assert!(find(&rt, "band-icon").is_some());
    press(&mut rt, "band-icon");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_some());
    send_key(&mut rt, Key::Escape, BARE);

    // Row menu still offers Choose icon.
    let first = active_rows(&rt)[0].clone();
    secondary_press(&mut rt, &key_of(&first));
    assert_eq!(
        element(&rt, "row-menu-icon").label.as_deref(),
        Some(words::CHOOSE_ICON)
    );
}

#[test]
fn unreadable_row_menu_offers_delete_alone_and_opens_delete_dialog() {
    let (mut rt, _) = running_posed("sidebar-detailed", Platform::Mac);
    let unreadable = active_rows(&rt).last().cloned().expect("unreadable row");
    secondary_press(&mut rt, &key_of(&unreadable));
    assert_eq!(
        element(&rt, "row-menu-delete").label.as_deref(),
        Some(words::DELETE)
    );
    assert!(!is_disabled(&rt, "row-menu-delete"));
    for absent in [
        "row-menu-open",
        "row-menu-settle",
        "row-menu-rename",
        "row-menu-icon",
    ] {
        assert!(
            find(&rt, absent).is_none(),
            "unreadable row must omit {absent}"
        );
    }
    press(&mut rt, "row-menu-delete");
    settle(&mut rt);
    assert!(find(&rt, "delete-dialog").is_some());
}

#[test]
fn every_e17_dialog_scene_renders_expected_elements() {
    for (scene, expected_key) in [
        ("rename-dialog", "rename-dialog-derive"),
        ("rename-dialog-error", "rename-dialog-error"),
        ("delete-dialog", "delete-dialog-cancel"),
        ("delete-dialog-working", "delete-dialog-error"),
        ("sidebar-menu-working", "row-menu-delete"),
        ("sidebar-menu-unreadable", "row-menu-delete"),
        ("icon-picker", "icon-picker-focused-name"),
        ("workspace-row-menu", "workspace-row-menu-icon"),
    ] {
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, scene);
        settle(&mut rt);
        assert!(
            find(&rt, expected_key).is_some(),
            "scene {scene:?} must draw {expected_key:?}"
        );
    }
}

#[test]
fn rename_overlong_slash_command_derivation_cancel_and_derivation_failure() {
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let overlong = format!("/rename {}", "x".repeat(MAX_TITLE_CHARS + 5));
    rt.update(move |w, tx| {
        w.composer.text = overlong;
        w.composed();
        w.submit_tx(shaman_protocol::PromptDelivery::Steer, tx);
    });
    settle(&mut rt);
    assert!(
        find(&rt, "rename-dialog").is_some(),
        "overlong /rename opens the Rename dialog so the reader can edit it"
    );
    assert!(find(&rt, "rename-dialog-error").is_some());

    let opening_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::AskTitleProposalOffer { opening_id, .. }) => {
                Some(opening_id)
            }
            _ => None,
        })
        .expect("offer asked");
    hand(
        &mut rt,
        RuntimeEvent::TitleProposalOffered {
            opening_id,
            offered: true,
        },
    );
    settle(&mut rt);

    // Start deriving, then press Esc to cancel derivation (dialog stays open, text restored).
    send_key(
        &mut rt,
        Key::Text("g".to_owned()),
        primary_mods(Platform::Mac),
    );
    let _ = asked(&mut replies);
    assert!(find(&rt, "rename-dialog-deriving").is_some());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        find(&rt, "rename-dialog").is_some(),
        "Esc while deriving cancels derivation and keeps dialog open"
    );
    assert!(find(&rt, "rename-dialog-deriving").is_none());
    assert!(
        asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::CancelTitleProposal)))
    );

    // Derive again and fail: error is said inside the dialog.
    send_key(
        &mut rt,
        Key::Text("g".to_owned()),
        primary_mods(Platform::Mac),
    );
    let req_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ProposeSessionTitle { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .expect("second derivation asked");
    hand(
        &mut rt,
        RuntimeEvent::TitleProposed {
            request_id: req_id,
            result: Err("provider unavailable".to_owned()),
        },
    );
    settle(&mut rt);
    assert!(
        text_of(&rt, "rename-dialog-error").contains("provider unavailable"),
        "derivation failure appears inside the dialog"
    );
}

#[test]
fn remote_icon_is_never_chosen_in_the_desktop_app() {
    // Pressing the Remote name/icon in the band opens no Icon Picker.
    let (mut rt, _) = running_posed("band-remote", Platform::Mac);
    press(&mut rt, "band-remote");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_none());
    secondary_press(&mut rt, "band-remote");
    assert!(find(&rt, "icon-picker-dialog").is_none());

    // Esc from Workspace Icon Picker returns cleanly to the Workspace Picker.
    let (mut rt, _) = running_posed("workspace-picker", Platform::Mac);
    secondary_press(&mut rt, "workspace-picker-row-1");
    press(&mut rt, "workspace-row-menu-icon");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_some());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, "icon-picker-dialog").is_none());
    assert!(find(&rt, "workspace-picker-dialog").is_some());
}

#[test]
fn icon_picker_updates_active_descendant_and_focus_selected_for_screen_readers() {
    let (mut rt, _) = running_posed("mac", Platform::Mac);
    press(&mut rt, "band-icon");
    settle(&mut rt);
    assert!(find(&rt, "icon-picker-dialog").is_some());

    let catalog = shaman_icons::entries();
    let first_key = crate::dialogs::icon::cell_key(catalog[0].name);
    let second_key = crate::dialogs::icon::cell_key(catalog[1].name);

    let assert_active = |rt: &Runtime<Window>, active_key: &str, inactive_key: Option<&str>| {
        let tree = rt.accessibility_tree();
        let (_, search) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("icon-picker-search"))
            .expect("icon-picker-search node");
        let (active_id, active_node) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(active_key))
            .unwrap_or_else(|| panic!("expected cell node {active_key:?}"));
        assert_eq!(
            search.active_descendant(),
            Some(*active_id),
            "icon-picker-search active_descendant should point to {active_key:?}"
        );
        assert_eq!(
            active_node.is_selected(),
            Some(true),
            "focused icon cell {active_key:?} should report selected"
        );
        if let Some(other_key) = inactive_key {
            let (_, other_node) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some(other_key))
                .unwrap_or_else(|| panic!("expected cell node {other_key:?}"));
            assert_ne!(
                other_node.is_selected(),
                Some(true),
                "unfocused icon cell {other_key:?} must not report selected"
            );
        }
    };

    assert_active(&rt, &first_key, Some(&second_key));

    send_key(&mut rt, Key::Right, BARE);
    assert_active(&rt, &second_key, Some(&first_key));

    send_key(&mut rt, Key::Text("rust".to_owned()), BARE);
    assert_active(&rt, &crate::dialogs::icon::cell_key("dev-rust"), None);
}

#[test]
fn rename_untitled_session_prefills_empty_field_while_delete_falls_back_to_session_id() {
    let (mut rt, _) = running_posed("sidebar-detailed", Platform::Mac);
    let listed_ref = active_rows(&rt)[1].clone();

    // Open an untitled idle Session (empty title on snapshot).
    let open_sess = crate::fixtures::session();
    let open_ref = SessionReference::new(Outlook::Local, open_sess.id);
    rt.update(move |w, _| {
        let mut snap = crate::fixtures::snapshot(&open_sess, "");
        snap.session.status = shaman_protocol::SessionStatus::Idle;
        crate::fixtures::open(w, snap);
    });
    // Clear a listed non-open Session's title to untitled ("").
    crate::testing::land(
        &mut rt,
        crate::testing::server(ManagedEvent::SessionTitleChanged(
            shaman_protocol::SessionTitleChanged {
                session_id: listed_ref.session_id,
                title: String::new(),
                title_pending: false,
                icon: None,
            },
        )),
    );
    settle(&mut rt);

    // Rename on the untitled open Session opens empty ("0/80"), not prefilled with its UUID.
    rt.update({
        let open_ref = open_ref.clone();
        move |w, _| {
            w.open_rename_dialog(open_ref, None);
        }
    });
    settle(&mut rt);
    assert_eq!(rt.state.dialogs.rename_edit.text, "");
    assert_eq!(
        text_of(&rt, "rename-dialog-count"),
        format!("0/{MAX_TITLE_CHARS}")
    );
    send_key(&mut rt, Key::Escape, BARE);

    // Rename on the untitled non-open listed Session also opens empty ("0/80").
    rt.update({
        let listed_ref = listed_ref.clone();
        move |w, _| {
            w.open_rename_dialog(listed_ref, None);
        }
    });
    settle(&mut rt);
    assert_eq!(rt.state.dialogs.rename_edit.text, "");
    assert_eq!(
        text_of(&rt, "rename-dialog-count"),
        format!("0/{MAX_TITLE_CHARS}")
    );
    send_key(&mut rt, Key::Escape, BARE);

    // Delete on the untitled open Session still falls back to its Session ID in the confirmation prompt.
    rt.update({
        let open_ref = open_ref.clone();
        move |w, _| {
            w.open_delete_dialog(open_ref);
        }
    });
    settle(&mut rt);
    assert!(
        text_of(&rt, "delete-dialog-prompt").contains(&open_ref.session_id.to_string()),
        "Delete prompt should fall back to Session ID when untitled"
    );
}
