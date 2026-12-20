use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{Key as RuneKey, KeyEvent, Mods, Runtime};
use shaman_client_model::chord::{Chord, Key, Modifiers};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{ClientEvent, ClientTransition, ReaderAct};
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::keys::{ComposerMode, FocusedSurface, KeySurface};
use shaman_client_model::notice::NoticeSeverity;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    ActivityId, ActivityStatus, ApprovalId, ApprovalSubject, Outlook, Prompt, PromptDelivery,
    PromptId, PromptOrder, PromptStatus, Session, SessionId, SessionListItem, SessionReference,
    SessionSnapshot, SessionTimestamp, SubagentTreeRevision, SubagentTreeSnapshot,
};

use super::*;
use crate::approval::{APPROVAL_DISMISS_KEY, APPROVAL_OPEN_DIFF_SHEET_KEY};
use crate::composer::queue::{QUEUED_PROMPTS_KEY, card_cancel_key, card_edit_key, card_steer_key};
use crate::diff_sheet::DIFF_SHEET_CLOSE_KEY;
use crate::fixtures;
use crate::layout::{ASIDE, OPENING_SIZE, SIDEBAR, least_width};
use crate::notice_strip::{NoticeAction, StripNotice, StripNoticeId, StripNoticeKind};
use crate::os::Recorded;
use crate::sessions::key_of;
use crate::subagent::{
    SUBAGENT_BAR_BACK_KEY, SUBAGENT_BAR_KEY, SUBAGENT_BAR_SUBAGENTS_KEY, SUBAGENT_PICKER_HINTS_KEY,
    SUBAGENT_PICKER_KEY,
};
use crate::testing::{
    Opened, Opening, answered, asked, element, find, hand, land, pose, press, running, server,
    text_of,
};

type DesktopReplies = Replies<crate::run::Desktop>;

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

fn focused_path(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .map(|e| e.path)
}

fn focused_key(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn is_sidebar_search_focused(rt: &Runtime<Window>) -> bool {
    rt.state.sidebar.search.focused
        && focused_path(rt).is_some_and(|p| p.contains("sidebar-search"))
}

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

fn attached_window(platform: Platform) -> (Runtime<Window>, DesktopReplies, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = Opening::new().open();
    let replies = running(&mut rt);
    rt.update(move |w, _| {
        w.platform = platform;
        w.sidebar.clock = crate::sessions::Clock::Held(Rc::new(Cell::new(crate::testing::NOW)));
    });
    rt.frame(0.0);
    settled(&mut rt);
    (rt, replies, recorded)
}

fn list_sessions(
    rt: &mut Runtime<Window>,
    replies: &mut DesktopReplies,
    items: Vec<SessionListItem>,
) {
    let req = asked(replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(req)) => Some(req),
            _ => None,
        })
        .expect("initial ListSessions request");
    hand(
        rt,
        RuntimeEvent::SessionsListed {
            request: req,
            sessions: items,
        },
    );
}

fn open_and_attach(rt: &mut Runtime<Window>, snapshot: SessionSnapshot) -> SessionReference {
    let reference = SessionReference::new(Outlook::Local, snapshot.session.id);
    let r = reference.clone();
    rt.update(move |w, _| w.open_session(r));
    rt.frame(0.0);
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    rt.frame(0.0);
    reference
}

fn session_with_working_turn_and_approval(
    title: &str,
) -> (Session, SessionSnapshot, ApprovalId, ActivityId) {
    let s = fixtures::session();
    let mut snap = fixtures::snapshot(&s, title);
    let (turn_id, _) = fixtures::still_working(&mut snap);
    let fc_id = fixtures::act(&mut snap, fixtures::proposed_edit(turn_id, "src/lib.rs"));
    let (approval_id, _) = fixtures::pending_approval(
        &mut snap,
        turn_id,
        ApprovalSubject::FileChange {
            paths: vec![fixtures::workspace().join("src/lib.rs")],
            grant_root: None,
        },
        Some(fc_id),
        Some("Update library"),
    );
    (s, snap, approval_id, fc_id)
}

fn tree_with_working_child(parent: &Session, child_id: SessionId) -> SubagentTreeSnapshot {
    SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            parent,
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
    }
}

#[test]
fn every_spec_window_chord_matches_and_formats_in_each_platforms_form() {
    for platform in Platform::ALL {
        for (ch, shift, expected, mac_label, pc_label) in [
            ('b', false, SemanticCommandId::SidebarToggle, "⌘B", "Ctrl+B"),
            (
                'b',
                true,
                SemanticCommandId::AsideToggle,
                "⇧⌘B",
                "Ctrl+Shift+B",
            ),
            ('n', false, SemanticCommandId::SessionNew, "⌘N", "Ctrl+N"),
            ('l', false, SemanticCommandId::SessionList, "⌘L", "Ctrl+L"),
            ('o', false, SemanticCommandId::WorkspaceList, "⌘O", "Ctrl+O"),
            (
                'm',
                true,
                SemanticCommandId::ModelList,
                "⇧⌘M",
                "Ctrl+Shift+M",
            ),
            (
                't',
                false,
                SemanticCommandId::ModelOptionReasoningCycle,
                "⌘T",
                "Ctrl+T",
            ),
            (
                'g',
                false,
                SemanticCommandId::ApprovalPostureCycle,
                "⌘G",
                "Ctrl+G",
            ),
            ('i', false, SemanticCommandId::ApprovalOpen, "⌘I", "Ctrl+I"),
            (
                'e',
                false,
                SemanticCommandId::ComposerPasteExpand,
                "⌘E",
                "Ctrl+E",
            ),
            ('r', false, SemanticCommandId::RemoteRetry, "⌘R", "Ctrl+R"),
            (',', false, SemanticCommandId::SettingsOpen, "⌘,", "Ctrl+,"),
            (
                'p',
                true,
                SemanticCommandId::CommandPaletteOpen,
                "⇧⌘P",
                "Ctrl+Shift+P",
            ),
        ] {
            let ev = KeyEvent {
                key: RuneKey::Command(ch),
                mods: if shift {
                    primary_shift(platform)
                } else {
                    primary(platform)
                },
            };
            assert_eq!(pressed(platform, &ev), Some(expected), "{platform:?}: {ch}");
            let expected_label = match platform {
                Platform::Mac => mac_label,
                Platform::Windows | Platform::Linux => pc_label,
            };
            assert_eq!(
                command_label(platform, expected).as_deref(),
                Some(expected_label),
                "{platform:?}: label for {expected:?}"
            );
            let bare_ev = KeyEvent {
                key: RuneKey::Text(ch.to_string()),
                mods: BARE,
            };
            assert_eq!(pressed(platform, &bare_ev), None, "{platform:?}: {ch} bare");
        }

        // ⌘K / Ctrl+K and ⌘P / Ctrl+P stay unbound.
        for unbound in ['k', 'p'] {
            let ev = KeyEvent {
                key: RuneKey::Command(unbound),
                mods: primary(platform),
            };
            assert_eq!(
                pressed(platform, &ev),
                None,
                "{platform:?}: {unbound} stays unbound"
            );
        }

        // ApplicationExit is ⌘Q on Mac alone, and none off macOS.
        let q_ev = KeyEvent {
            key: RuneKey::Command('q'),
            mods: primary(platform),
        };
        if platform == Platform::Mac {
            assert_eq!(
                pressed(platform, &q_ev),
                Some(SemanticCommandId::ApplicationExit)
            );
            assert_eq!(
                command_label(platform, SemanticCommandId::ApplicationExit).as_deref(),
                Some("⌘Q")
            );
        } else {
            assert_eq!(pressed(platform, &q_ev), None);
            assert_eq!(
                command_label(platform, SemanticCommandId::ApplicationExit),
                None
            );
        }

        // Bare Esc is formatted consistently as "Esc" across every platform.
        assert_eq!(format_chord(platform, bare_chord(Key::Esc)), "Esc");
        assert_eq!(
            format_chord(platform, Chord::new(Key::Enter, Modifiers::PRIMARY)),
            match platform {
                Platform::Mac => "⌘↩",
                Platform::Windows | Platform::Linux => "Ctrl+Enter",
            }
        );
    }
}

#[test]
fn window_chords_answer_from_any_pane_and_not_under_overlays_and_unbuilt_surfaces_do_nothing() {
    for platform in Platform::ALL {
        let (mut rt, mut replies, _recorded) = attached_window(platform);
        let s1 = fixtures::session();
        list_sessions(
            &mut rt,
            &mut replies,
            vec![fixtures::listed_at(
                &s1,
                "First",
                SessionTimestamp(crate::testing::NOW),
            )],
        );
        let _ = open_and_attach(&mut rt, fixtures::snapshot(&s1, "First"));
        let _ = asked(&mut replies);

        // Settings chord toggles the settings view open and shut without writing to the composer line.
        send_chord(&mut rt, platform, ',', false);
        assert!(
            rt.state.settings.is_open(),
            "{platform:?}: Settings chord opens the settings view"
        );
        assert!(
            find(&rt, "composer-line").is_none(),
            "{platform:?}: Settings chord writes nothing to the composer line"
        );
        send_chord(&mut rt, platform, ',', false);
        assert!(
            !rt.state.settings.is_open(),
            "{platform:?}: Settings chord again closes the settings view"
        );

        // A command the desktop app does not carry out does nothing and writes nothing to the composer line.
        let mut handled = true;
        rt.update(|w, tx| handled = w.run_command(SemanticCommandId::TranscriptTurnsToggle, tx));
        rt.frame(0.0);
        assert!(
            !handled,
            "{platform:?}: unhandled command returns false without acting"
        );
        assert!(
            find(&rt, "composer-line").is_none(),
            "{platform:?}: unhandled command says nothing"
        );

        // Command palette chord toggles the palette open and shut.
        send_chord(&mut rt, platform, 'p', true);
        assert!(rt.state.model.command_palette().is_open());
        send_chord(&mut rt, platform, 'p', true);
        assert!(!rt.state.model.command_palette().is_open());

        // Chords for listed commands that cannot act are refused with their availability sentence on the composer line.
        send_chord(&mut rt, platform, 't', false);
        assert_eq!(
            text_of(&rt, "composer-line"),
            "No concrete model is loaded yet; use /models to choose one"
        );
        send_chord(&mut rt, platform, 'e', false);
        assert_eq!(
            text_of(&rt, "composer-line"),
            "The draft has no collapsed paste to expand"
        );

        // Retry remote with no unreachable remote reports the availability sentence.
        send_chord(&mut rt, platform, 'r', false);
        assert_eq!(text_of(&rt, "composer-line"), "No remote is unreachable");

        // Open pending intervention with none pending reports the availability sentence.
        send_chord(&mut rt, platform, 'i', false);
        assert_eq!(text_of(&rt, "composer-line"), "No intervention is pending");

        // Window chords answer while keys rest in the Aside and in the Sidebar.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        send_chord(&mut rt, platform, 'b', false);
        assert!(
            !rt.state.panes.sidebar.is_open(),
            "{platform:?}: Toggle sidebar answers from Aside"
        );
        send_chord(&mut rt, platform, 'b', false);
        assert!(rt.state.panes.sidebar.is_open());

        send_chord(&mut rt, platform, 'l', false);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
        assert!(is_sidebar_search_focused(&rt));
        send_chord(&mut rt, platform, 'b', true);
        assert!(
            !rt.state.panes.aside.is_open(),
            "{platform:?}: Toggle aside answers from Sidebar"
        );
        send_chord(&mut rt, platform, 'b', true);
        assert!(rt.state.panes.aside.is_open());

        // Under a dialog (Workspace Picker), window chords do NOT answer.
        send_chord(&mut rt, platform, 'o', false);
        assert!(rt.state.model.workspace_picker().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::WorkspacePicker);
        let sidebar_before = rt.state.panes.sidebar.is_open();
        let aside_before = rt.state.panes.aside.is_open();
        send_chord(&mut rt, platform, 'b', false);
        send_chord(&mut rt, platform, 'b', true);
        send_chord(&mut rt, platform, 'l', false);
        assert_eq!(rt.state.panes.sidebar.is_open(), sidebar_before);
        assert_eq!(rt.state.panes.aside.is_open(), aside_before);
        assert!(rt.state.model.workspace_picker().is_open());
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(!rt.state.model.workspace_picker().is_open());

        // Under the Diff Sheet, window chords do NOT answer.
        let (_, snap_with_fc, _, fc_id) = session_with_working_turn_and_approval("Diffed");
        let _ = open_and_attach(&mut rt, snap_with_fc);
        rt.update(move |w, _| w.open_diff_sheet(fc_id));
        rt.frame(0.0);
        assert!(rt.state.model.diff_sheet().is_some());
        assert_eq!(rt.state.model.key_surface(), KeySurface::DiffSheet);
        send_chord(&mut rt, platform, 'b', false);
        send_chord(&mut rt, platform, 'b', true);
        send_chord(&mut rt, platform, 'o', false);
        assert!(rt.state.panes.sidebar.is_open());
        assert!(rt.state.panes.aside.is_open());
        assert!(!rt.state.model.workspace_picker().is_open());
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(rt.state.model.diff_sheet().is_none());

        // Under the reconnect overlay, window chords do NOT answer.
        land(
            &mut rt,
            server(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            })),
        );
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
        assert!(rt.state.reconnect_overlay_open());
        send_chord(&mut rt, platform, 'b', false);
        send_chord(&mut rt, platform, 'b', true);
        send_chord(&mut rt, platform, 'l', false);
        assert!(rt.state.panes.sidebar.is_open());
        assert!(rt.state.panes.aside.is_open());
        land(&mut rt, answered());
        assert!(!rt.state.reconnect_overlay_open());
    }
}

#[test]
fn toggle_sidebar_and_toggle_aside_show_or_hide_and_move_no_keys() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        press(&mut rt, "composer");
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Toggle sidebar off and back on: keys never leave composer.
        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);
        assert!(rt.state.panes.sidebar.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Toggle aside off and back on: keys never leave composer.
        send_chord(&mut rt, platform, 'b', true);
        settled(&mut rt);
        assert!(!rt.state.panes.aside.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        send_chord(&mut rt, platform, 'b', true);
        settled(&mut rt);
        assert!(rt.state.panes.aside.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // While Aside holds focus, Toggle sidebar moves no keys.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));
        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);

        // While Sidebar holds focus, Toggle aside moves no keys.
        send_chord(&mut rt, platform, 'l', false);
        assert!(is_sidebar_search_focused(&rt));
        send_chord(&mut rt, platform, 'b', true);
        settled(&mut rt);
        assert!(!rt.state.panes.aside.is_open());
        assert!(is_sidebar_search_focused(&rt));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);

        // Hiding the pane that currently holds focus returns keys cleanly to composer.
        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    }
}

#[test]
fn keyboard_navigation_reaches_the_settled_heading_before_its_rows() {
    let platform = Platform::Mac;
    let (mut rt, mut replies, _recorded) = attached_window(platform);
    let now = SessionTimestamp(crate::testing::NOW);
    let session = fixtures::session();
    let mut item = fixtures::listed_at(&session, "Done", now);
    fixtures::summary_of(&mut item).settled_at = Some(now);
    list_sessions(&mut rt, &mut replies, vec![item]);

    send_chord(&mut rt, platform, 'l', false);
    settled(&mut rt);
    assert_eq!(
        rt.state.sidebar.highlighted,
        Some(crate::sessions::SidebarItem::Heading)
    );
    send_key(&mut rt, RuneKey::Right, BARE);
    assert!(rt.state.sidebar.shelf.expanded());
    send_key(&mut rt, RuneKey::Down, BARE);
    assert_eq!(
        rt.state.active_sidebar_highlight(),
        Some(SessionReference::new(Outlook::Local, session.id))
    );
    send_key(&mut rt, RuneKey::Up, BARE);
    send_key(&mut rt, RuneKey::Left, BARE);
    assert!(!rt.state.sidebar.shelf.expanded());
    send_key(&mut rt, RuneKey::Enter, BARE);
    assert!(rt.state.sidebar.shelf.expanded());
    assert!(is_sidebar_search_focused(&rt));
}

#[test]
fn switch_session_focuses_sidebar_search_opens_or_peeks_navigates_and_opens_row_menu() {
    for platform in Platform::ALL {
        let (mut rt, mut replies, _recorded) = attached_window(platform);
        let now = SessionTimestamp(crate::testing::NOW);
        // 14 readable rows plus an unreadable row after index 0 to test stepping, paging, and skipping unreadable.
        let mut sessions = Vec::new();
        let mut items = Vec::new();
        for idx in 0..14 {
            let s = fixtures::session();
            let mut item = fixtures::listed_at(&s, &format!("Session {idx:02}"), now);
            fixtures::summary_of(&mut item).updated_at =
                SessionTimestamp(now.0 - (idx as u64 + 1) * 60_000);
            sessions.push(SessionReference::new(Outlook::Local, s.id));
            items.push(item);
            if idx == 0 {
                let bad = fixtures::session();
                items.push(fixtures::unreadable(
                    &bad,
                    "Corrupt row",
                    SessionTimestamp(now.0 - 90_000),
                ));
            }
        }
        list_sessions(&mut rt, &mut replies, items);

        // Shut Sidebar on a wide window: ⌘L / Ctrl+L opens Sidebar docked and puts keys in search box.
        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_open());

        send_chord(&mut rt, platform, 'l', false);
        settled(&mut rt);
        assert!(
            rt.state.panes.sidebar.is_open(),
            "{platform:?}: wide Switch session docks Sidebar"
        );
        assert!(is_sidebar_search_focused(&rt));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[0])
        );

        // ↓ steps over the unreadable row directly to sessions[1]; ↑ returns to sessions[0].
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[1]),
            "{platform:?}: ↓ skips unreadable row"
        );
        send_key(&mut rt, RuneKey::Up, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[0])
        );

        // PageDown pages forward by SIDEBAR_PAGE_STEP (10), PageUp returns to 0.
        send_key(&mut rt, RuneKey::PageDown, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[10]),
            "{platform:?}: PageDown steps by page"
        );
        send_key(&mut rt, RuneKey::PageUp, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[0])
        );

        // On Mac alone, ⌃N / ⌃P step; off Mac Ctrl+N starts a new Session instead of stepping.
        send_key(&mut rt, RuneKey::Command('n'), Mods { ctrl: true, ..BARE });
        if platform == Platform::Mac {
            assert_eq!(
                rt.state.active_sidebar_highlight().as_ref(),
                Some(&sessions[1]),
                "Mac: ⌃N moves highlight down"
            );
            send_key(&mut rt, RuneKey::Command('p'), Mods { ctrl: true, ..BARE });
            assert_eq!(
                rt.state.active_sidebar_highlight().as_ref(),
                Some(&sessions[0]),
                "Mac: ⌃P moves highlight up"
            );
        } else {
            assert_eq!(
                rt.state.model.key_surface(),
                KeySurface::Composer,
                "{platform:?}: Ctrl+N begins a new Session instead of stepping"
            );
            // Re-enter Sidebar search for the Menu / Shift+F10 / Return checks.
            send_chord(&mut rt, platform, 'l', false);
            assert!(is_sidebar_search_focused(&rt));
        }

        // Step to sessions[1], then open its row menu via the Menu key and via Shift+F10.
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[1])
        );

        send_key(&mut rt, RuneKey::ContextMenu, BARE);
        assert_eq!(
            rt.state.sidebar.menu.as_ref().map(|m| &m.session),
            Some(&sessions[1]),
            "{platform:?}: Menu key opens highlighted row's menu"
        );
        assert!(find(&rt, "row-menu-open").is_some());
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(rt.state.sidebar.menu.is_none());
        assert!(is_sidebar_search_focused(&rt));

        send_key(
            &mut rt,
            RuneKey::Function(10),
            Mods {
                shift: true,
                ..BARE
            },
        );
        assert_eq!(
            rt.state.sidebar.menu.as_ref().map(|m| &m.session),
            Some(&sessions[1]),
            "{platform:?}: Shift+F10 opens highlighted row's menu"
        );
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(rt.state.sidebar.menu.is_none());

        // Return opens the highlighted row and gives the keys back to the composer.
        let _ = asked(&mut replies);
        send_key(&mut rt, RuneKey::Enter, BARE);
        assert_eq!(rt.state.model.open().route(), Some(&sessions[1]));
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // On a narrow window (Sidebar collapsed for want of room), ⌘L / Ctrl+L opens the Sidebar's PEEK.
        let narrow = least_width(SIDEBAR.opens_at) - 16.0;
        rt.set_viewport((narrow, OPENING_SIZE.height), 2.0);
        rt.frame(0.0);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_open());

        send_chord(&mut rt, platform, 'l', false);
        settled(&mut rt);
        assert!(
            rt.state.panes.sidebar.is_peeking(),
            "{platform:?}: narrow Switch session peeks the Sidebar"
        );
        assert!(!rt.state.panes.sidebar.is_open());
        assert!(is_sidebar_search_focused(&rt));

        // Opening a row from the peek ends the peek and returns keys to composer.
        send_key(&mut rt, RuneKey::Up, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&sessions[0])
        );
        send_key(&mut rt, RuneKey::Enter, BARE);
        assert!(!rt.state.panes.sidebar.is_peeking());
        assert_eq!(rt.state.model.open().route(), Some(&sessions[0]));
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        assert!(find(&rt, &key_of(&sessions[0])).is_some() || !rt.state.panes.sidebar.is_open());
    }
}

#[test]
fn f6_and_shift_f6_carry_keys_between_sidebar_main_notice_strip_and_aside_in_order() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        press(&mut rt, "composer");
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Forward F6: Main (composer) -> Aside -> Sidebar -> Main (composer).
        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("aside"),
            "{platform:?}: F6 -> Aside"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert!(
            is_sidebar_search_focused(&rt),
            "{platform:?}: F6 -> Sidebar (got {:?})",
            focused_path(&rt)
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("composer"),
            "{platform:?}: F6 -> Main (composer)"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Backward Shift+F6: Main -> Sidebar -> Aside -> Main.
        let shift = Mods {
            shift: true,
            ..BARE
        };
        send_key(&mut rt, RuneKey::Function(6), shift);
        assert!(
            is_sidebar_search_focused(&rt),
            "{platform:?}: Shift+F6 -> Sidebar"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);

        send_key(&mut rt, RuneKey::Function(6), shift);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("aside"),
            "{platform:?}: Shift+F6 -> Aside"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);

        send_key(&mut rt, RuneKey::Function(6), shift);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("composer"),
            "{platform:?}: Shift+F6 -> Main"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // With a Notice standing, F6 visits Notice Strip between Main and Aside.
        rt.update(|w, _| {
            w.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("test"),
                id: StripNoticeId::Custom("test", 1),
                severity: NoticeSeverity::Warning,
                text: "Check settings.".to_owned(),
                action: Some(NoticeAction::Custom {
                    label: "Inspect",
                    id: "inspect",
                }),
            });
        });
        rt.frame(0.0);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("notice-strip-action"),
            "{platform:?}: F6 -> Notice Strip"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::NoticeStrip);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert!(is_sidebar_search_focused(&rt));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Dismiss the notice, close Sidebar -> F6 cycles Main <-> Aside only.
        press(&mut rt, "notice-strip-close");
        press(&mut rt, "composer");
        send_chord(&mut rt, platform, 'b', false);
        settled(&mut rt);
        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));
        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

        // Reopen Sidebar, close Aside -> F6 cycles Main <-> Sidebar only.
        send_chord(&mut rt, platform, 'b', false);
        send_chord(&mut rt, platform, 'b', true);
        settled(&mut rt);
        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert!(is_sidebar_search_focused(&rt));
        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    }

    // macOS with Full Keyboard Access off: Tab visits fields and lists (skipping toolbar buttons), while F6 still
    // visits Sidebar, Main, and Aside.
    let (mut rt, _replies, _recorded) = attached_window(Platform::Mac);
    rt.set_full_keyboard_access(false);
    rt.frame(0.0);
    press(&mut rt, "composer");
    let mut visited = Vec::new();
    for _ in 0..4 {
        send_key(&mut rt, RuneKey::Tab, BARE);
        visited.push(focused_path(&rt).unwrap_or_default());
    }
    assert!(
        visited.iter().any(|p| p.contains("aside")),
        "Full Keyboard Access off: Tab visits Aside list ({visited:?})"
    );
    assert!(
        visited.iter().any(|p| p.contains("sidebar-search")),
        "Full Keyboard Access off: Tab visits Sidebar search field ({visited:?})"
    );
    assert!(
        !visited
            .iter()
            .any(|p| p.contains("aside-toggle") || p.contains("sidebar-toggle")),
        "Full Keyboard Access off: Tab skips toolbar icon buttons ({visited:?})"
    );
}

#[test]
fn list_keys_are_arrows_everywhere_and_ctrl_n_p_on_mac_alone() {
    for platform in Platform::ALL {
        assert_eq!(
            list_step(platform, &KeyEvent::from(RuneKey::Up)),
            Some(ListStep::Previous)
        );
        assert_eq!(
            list_step(platform, &KeyEvent::from(RuneKey::Down)),
            Some(ListStep::Next)
        );
        let ctrl_p = KeyEvent {
            key: RuneKey::Command('p'),
            mods: Mods { ctrl: true, ..BARE },
        };
        let ctrl_n = KeyEvent {
            key: RuneKey::Command('n'),
            mods: Mods { ctrl: true, ..BARE },
        };
        if platform == Platform::Mac {
            assert_eq!(list_step(platform, &ctrl_p), Some(ListStep::Previous));
            assert_eq!(list_step(platform, &ctrl_n), Some(ListStep::Next));
        } else {
            assert_eq!(list_step(platform, &ctrl_p), None);
            assert_eq!(list_step(platform, &ctrl_n), None);
        }
    }

    // Empty composer: ⌃N opens the Subagent Picker on Mac alone; off Mac Ctrl+N starts a new Session.
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        let parent = fixtures::session();
        let child_id = SessionId::new();
        let snap = fixtures::snapshot(&parent, "Parent");
        let parent_ref = open_and_attach(&mut rt, snap);
        let tree = tree_with_working_child(&parent, child_id);
        rt.update(move |w, _| fixtures::subagent_tree(w, parent_ref, tree));
        rt.frame(0.0);
        press(&mut rt, "composer");
        assert!(rt.state.composer.text.is_empty());

        send_key(&mut rt, RuneKey::Command('n'), Mods { ctrl: true, ..BARE });
        if platform == Platform::Mac {
            assert!(
                rt.state.model.subagent_picker().is_open(),
                "Mac: ⌃N in empty composer opens Subagent Picker"
            );
            send_key(&mut rt, RuneKey::Escape, BARE);
            assert!(!rt.state.model.subagent_picker().is_open());
        } else {
            assert!(
                !rt.state.model.subagent_picker().is_open(),
                "{platform:?}: Ctrl+N never opens Subagent Picker"
            );
            assert!(
                rt.state.model.open().route().is_none(),
                "{platform:?}: Ctrl+N begins a new Session"
            );
        }
    }
}

#[test]
fn esc_follows_the_specs_exact_six_step_order_never_clears_draft_and_never_leaves_composer() {
    for platform in Platform::ALL {
        let (mut rt, mut replies, _recorded) = attached_window(platform);
        let (parent, mut snap, approval_id, _fc_id) =
            session_with_working_turn_and_approval("Working session");
        snap.prompts = vec![Prompt {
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
        }];
        let s_ref = open_and_attach(&mut rt, snap);
        let child_id = SessionId::new();
        let tree = tree_with_working_child(&parent, child_id);
        let s_ref_tree = s_ref.clone();
        rt.update(move |w, _| fixtures::subagent_tree(w, s_ref_tree, tree));
        rt.frame(0.0);

        // Dismiss self-presented approval briefly so we can type a draft, then re-open approval and stack overlays.
        if rt.state.model.open_approval().is_some() {
            send_key(&mut rt, RuneKey::Escape, BARE);
        }
        press(&mut rt, "composer");
        rt.update(|w, _| {
            w.composer.text = "keep this draft".to_owned();
            w.composer.set_caret(15);
            w.composed();
        });
        rt.frame(0.0);

        // Put a Notice in the Notice Strip too: Esc while focused there must NOT dismiss it or interrupt.
        rt.update(|w, _| {
            w.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("stay"),
                id: StripNoticeId::Custom("stay", 1),
                severity: NoticeSeverity::Info,
                text: "Keep me visible.".to_owned(),
                action: None,
            });
        });
        rt.frame(0.0);
        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert_eq!(rt.state.model.key_surface(), KeySurface::NoticeStrip);
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(find(&rt, "notice-strip-text").is_some());
        assert!(!rt.state.model.interrupt_armed());
        press(&mut rt, "notice-strip-close");

        // Re-open pending Approval (step 4), then open Subagent Picker (step 2), then Workspace Picker (step 1).
        send_chord(&mut rt, platform, 'i', false);
        assert_eq!(rt.state.model.approval_panel().id(), Some(approval_id));
        rt.update(|w, _| {
            assert!(w.open_subagent_picker());
        });
        rt.frame(0.0);
        assert!(rt.state.model.subagent_picker().is_open());
        send_chord(&mut rt, platform, 'o', false);
        assert!(rt.state.model.workspace_picker().is_open());

        // Step 1: Esc shuts the topmost modal dialog (Workspace Picker); Subagent Picker and Approval remain.
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(
            !rt.state.model.workspace_picker().is_open(),
            "{platform:?}: Esc #1 shuts modal"
        );
        assert!(rt.state.model.subagent_picker().is_open());
        assert!(rt.state.model.open_approval().is_some());

        // Step 2: Esc shuts the Subagent Picker; Approval remains.
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: Esc #2 shuts Subagent Picker"
        );
        assert!(rt.state.model.open_approval().is_some());

        // Step 3a (Sidebar with search query): first Esc clears query leaving focus in Sidebar, second Esc leaves Sidebar.
        send_chord(&mut rt, platform, 'l', false);
        rt.update(|w, _| {
            w.sidebar.search.text = "working".to_owned();
            w.sidebar.search.set_caret(7);
        });
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);

        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(
            rt.state.sidebar.search.text.is_empty(),
            "{platform:?}: Esc #3a clears search query"
        );
        assert_eq!(
            rt.state.model.key_surface(),
            KeySurface::Sidebar,
            "{platform:?}: stays in Sidebar after clearing query"
        );
        assert!(rt.state.model.open_approval().is_some());

        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(
            rt.state.model.key_surface(),
            KeySurface::Intervention,
            "{platform:?}: second Esc leaves Sidebar back to main foot"
        );
        assert!(rt.state.model.open_approval().is_some());

        // Step 3b (Aside): Esc returns from Aside to main foot without dismissing Approval.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(
            rt.state.model.key_surface(),
            KeySurface::Intervention,
            "{platform:?}: Esc #3b leaves Aside back to main foot"
        );
        assert!(rt.state.model.open_approval().is_some());

        // Step 4: Esc dismisses the standing Approval, returning to Composer without arming interrupt.
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(
            rt.state.model.open_approval().is_none(),
            "{platform:?}: Esc #4 dismisses Approval"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        assert!(!rt.state.model.interrupt_armed());

        // Step 3c (QueuedPrompts): Esc exits queue back to Composer without arming interrupt.
        rt.update(|w, _| {
            w.apply_and_reply(ClientEvent::Reader(ReaderAct::OpenQueuedPrompts));
        });
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(rt.state.model.composer_mode(), ComposerMode::Draft);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        assert!(!rt.state.model.interrupt_armed());

        // Step 6: Esc in Composer arms interrupt; held repeats do nothing; second Esc interrupts; draft & focus stay!
        let _ = asked(&mut replies);
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(
            rt.state.model.interrupt_armed(),
            "{platform:?}: Esc #6a arms interrupt"
        );
        assert_eq!(rt.state.composer.text, "keep this draft");
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

        for _ in 0..3 {
            rt.repeat_key(KeyEvent::from(RuneKey::Escape));
            rt.frame(0.0);
        }
        assert!(
            rt.state.model.interrupt_armed(),
            "{platform:?}: held Esc repeat does not confirm"
        );

        send_key(&mut rt, RuneKey::Escape, BARE);
        let interrupted = asked(&mut replies)
            .into_iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::InterruptSession { .. })));
        assert!(
            interrupted,
            "{platform:?}: second Esc interrupts working Turn"
        );
        assert_eq!(
            rt.state.composer.text, "keep this draft",
            "{platform:?}: Esc never clears a draft"
        );
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("composer"),
            "{platform:?}: Esc never leaves the composer's field"
        );

        // Step 5: In a Subagent's Session, Esc leaves the Subagent's Session for its parent.
        let mut child_session = fixtures::subagent_session(parent.id, "claude", None);
        child_session.id = child_id;
        let child_snap = fixtures::snapshot(&child_session, "Scout");
        let _child_ref = open_and_attach(&mut rt, child_snap);
        assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentBar);
        assert_eq!(focused_key(&rt).as_deref(), Some(SUBAGENT_BAR_KEY));

        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(
            rt.state.model.open().route(),
            Some(&s_ref),
            "{platform:?}: Esc #5 leaves Subagent Session for parent"
        );
    }
}

#[test]
fn mac_cmd_q_and_cmd_w_quit_everywhere_and_off_macos_there_is_no_quit_or_close_chord() {
    for platform in Platform::ALL {
        let (mut rt, _replies, recorded) = attached_window(platform);

        // 1. Attached main window.
        send_key(&mut rt, RuneKey::Command('q'), primary(platform));
        send_key(&mut rt, RuneKey::Command('w'), primary(platform));
        if platform == Platform::Mac {
            assert_eq!(
                *recorded.quits.borrow(),
                2,
                "Mac: ⌘Q and ⌘W both quit from attached window"
            );
        } else {
            // Also try cmd+q / cmd+w off macOS: still never quits.
            send_key(&mut rt, RuneKey::Command('q'), Mods { cmd: true, ..BARE });
            send_key(&mut rt, RuneKey::Command('w'), Mods { cmd: true, ..BARE });
            assert_eq!(
                *recorded.quits.borrow(),
                0,
                "{platform:?}: no quit or close chord off macOS"
            );
        }

        // 2. Under a modal dialog (Workspace Picker).
        send_chord(&mut rt, platform, 'o', false);
        assert!(rt.state.model.workspace_picker().is_open());
        let before = *recorded.quits.borrow();
        send_key(&mut rt, RuneKey::Command('q'), primary(platform));
        send_key(&mut rt, RuneKey::Command('w'), primary(platform));
        let expected_delta = if platform == Platform::Mac { 2 } else { 0 };
        assert_eq!(
            *recorded.quits.borrow() - before,
            expected_delta,
            "{platform:?}: quit/close under dialog"
        );
        send_key(&mut rt, RuneKey::Escape, BARE);

        // 3. Under the reconnect overlay.
        land(
            &mut rt,
            server(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            })),
        );
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
        assert!(rt.state.reconnect_overlay_open());
        let before = *recorded.quits.borrow();
        send_key(&mut rt, RuneKey::Command('q'), primary(platform));
        send_key(&mut rt, RuneKey::Command('w'), primary(platform));
        assert_eq!(
            *recorded.quits.borrow() - before,
            expected_delta,
            "{platform:?}: quit/close under reconnect overlay"
        );

        // 4. Under a whole-window state (`start-failed`).
        pose(&mut rt, "start-failed");
        let before = *recorded.quits.borrow();
        send_key(&mut rt, RuneKey::Command('q'), primary(platform));
        send_key(&mut rt, RuneKey::Command('w'), primary(platform));
        assert_eq!(
            *recorded.quits.borrow() - before,
            expected_delta,
            "{platform:?}: quit/close under whole-window state"
        );
    }
}

#[test]
fn tooltips_and_buttons_print_each_platforms_formatted_key_from_one_formatter() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        let (aside_chord, new_chord, diff_chord, hidden_chord) = match platform {
            Platform::Mac => ("⇧⌘B", "⌘N", "⌘↩", "⌥H"),
            Platform::Windows | Platform::Linux => {
                ("Ctrl+Shift+B", "Ctrl+N", "Ctrl+Enter", "Alt+H")
            }
        };

        assert_eq!(
            element(&rt, "aside-toggle").help.as_deref(),
            Some(format!("Hide aside  {aside_chord}").as_str()),
            "{platform:?}: aside-toggle tooltip"
        );
        assert_eq!(
            element(&rt, "new-session").help.as_deref(),
            Some(format!("New session  {new_chord}").as_str()),
            "{platform:?}: new-session tooltip"
        );
        let sidebar_catalog = descriptor(SemanticCommandId::SidebarToggle)
            .window
            .and_then(|window| window.on(chord_platform(platform)))
            .expect("SidebarToggle has a window chord on every platform");
        assert_eq!(
            sidebar_catalog,
            Chord::primary('b').on(chord_platform(platform)),
            "{platform:?}: sidebar_toggle_shortcut_spec stays anchored to the shared catalog"
        );
        assert_eq!(sidebar_toggle_shortcut_spec(), "mod+b");
        let sidebar_help = element(&rt, "sidebar-toggle").help.unwrap_or_default();
        if platform == Platform::current() {
            let expected = tooltip_with_chord(
                "Hide sidebar",
                &command_label(platform, SemanticCommandId::SidebarToggle).unwrap(),
            );
            assert_eq!(
                sidebar_help, expected,
                "{platform:?}: sidebar-toggle tooltip matches formatted catalog chord"
            );
        } else {
            assert!(
                sidebar_help.contains("⌘B") || sidebar_help.contains("Ctrl+B"),
                "{platform:?}: sidebar-toggle tooltip uses Toggle sidebar chord, not Aside's: {sidebar_help:?}"
            );
        }
        assert!(
            !sidebar_help.contains("⇧⌘B") && !sidebar_help.contains("Ctrl+Shift+B"),
            "{platform:?}: sidebar-toggle tooltip does not show Rune's default ⇧⌘B: {sidebar_help:?}"
        );

        // Approval panel buttons + Diff Sheet close button tooltip.
        let (parent, snap, _, fc_id) = session_with_working_turn_and_approval("Approve");
        let _s_ref = open_and_attach(&mut rt, snap);
        rt.update(move |w, _| fixtures::deliver_edit_diff(w, fc_id, "src/lib.rs"));
        rt.frame(0.0);
        send_chord(&mut rt, platform, 'i', false);
        assert_eq!(
            text_of(&rt, APPROVAL_OPEN_DIFF_SHEET_KEY),
            format!("Diff sheet\n{diff_chord}")
        );
        assert_eq!(text_of(&rt, APPROVAL_DISMISS_KEY), "Dismiss\nEsc");

        rt.update(move |w, _| w.open_diff_sheet(fc_id));
        rt.frame(0.0);
        assert_eq!(
            element(&rt, DIFF_SHEET_CLOSE_KEY).help.as_deref(),
            Some("Close diff sheet  Esc")
        );
        send_key(&mut rt, RuneKey::Escape, BARE);
        send_key(&mut rt, RuneKey::Escape, BARE);

        // Subagent bar buttons + Subagent Picker close tooltip.
        let child_id = SessionId::new();
        let grandchild_id = SessionId::new();
        let mut child_session = fixtures::subagent_session(parent.id, "claude", None);
        child_session.id = child_id;
        let child_ref = open_and_attach(&mut rt, fixtures::snapshot(&child_session, "Scout"));
        let mut tree = tree_with_working_child(&parent, child_id);
        tree.subagents.push(fixtures::tree_entry(
            grandchild_id,
            child_id,
            1,
            "leaf",
            "Leaf",
            ActivityStatus::Active,
            Some("claude-haiku-4-5"),
        ));
        rt.update(move |w, _| fixtures::subagent_tree(w, child_ref, tree));
        rt.frame(0.0);
        assert_eq!(text_of(&rt, SUBAGENT_BAR_SUBAGENTS_KEY), "Subagents\n↓");
        assert_eq!(text_of(&rt, SUBAGENT_BAR_BACK_KEY), "Back\nEsc");
        send_key(&mut rt, RuneKey::Down, BARE);
        assert!(find(&rt, SUBAGENT_PICKER_KEY).is_some());
        let expected_enter = match platform {
            Platform::Mac => "↩",
            Platform::Windows | Platform::Linux => "Enter",
        };
        assert_eq!(
            text_of(&rt, SUBAGENT_PICKER_HINTS_KEY),
            format!("{expected_enter} open · x stop · Esc close"),
            "{platform:?}: Subagent Picker inline hints use unified key formatter"
        );
        send_key(&mut rt, RuneKey::Escape, BARE);

        // Workspace Picker close tooltip & Directory Browser hidden button.
        send_chord(&mut rt, platform, 'o', false);
        assert_eq!(
            element(&rt, "workspace-picker-close").help.as_deref(),
            Some("Close  Esc")
        );
        send_key(&mut rt, RuneKey::Command('o'), primary(platform));
        assert_eq!(
            text_of(&rt, "directory-browser-hidden"),
            format!("Show hidden\n{hidden_chord}")
        );
        assert_eq!(
            element(&rt, "directory-browser-close").help.as_deref(),
            Some("Close  Esc")
        );
    }
}

#[test]
fn model_and_view_focus_stay_reconciled_in_both_directions() {
    let (mut rt, _replies, _recorded) = attached_window(Platform::Mac);

    // Model -> View: moving FocusedSurface in the model moves Rune's focus on the next frame.
    rt.update(|w, _| {
        w.apply_and_reply(ClientEvent::Reader(ReaderAct::FocusSurface(
            FocusedSurface::Sidebar,
        )));
    });
    rt.frame(0.0);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
    assert!(is_sidebar_search_focused(&rt));

    rt.update(|w, _| {
        w.apply_and_reply(ClientEvent::Reader(ReaderAct::FocusSurface(
            FocusedSurface::Aside,
        )));
    });
    rt.frame(0.0);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
    assert_eq!(focused_key(&rt).as_deref(), Some("aside"));

    rt.update(|w, _| {
        w.apply_and_reply(ClientEvent::Reader(ReaderAct::FocusSurface(
            FocusedSurface::Main,
        )));
    });
    rt.frame(0.0);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // View -> Model: clicking Aside, F6 into Sidebar, and clicking composer each update model.key_surface().
    press(&mut rt, "aside");
    assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
    send_key(&mut rt, RuneKey::Function(6), BARE);
    assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
    assert!(is_sidebar_search_focused(&rt));
    press(&mut rt, "composer");
    assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
}

#[test]
fn tab_and_shift_tab_walk_across_panes_and_toolbar_buttons_with_full_keyboard_access_on() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        rt.set_full_keyboard_access(true);
        rt.frame(0.0);

        // Start in Aside and walk forward with Tab: leaving Aside onto a toolbar button must NOT hijack focus
        // back to the composer on the next frame.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);

        let mut saw_non_composer_control = false;
        let mut saw_sidebar_toggle = false;
        let mut saw_aside_toggle = false;
        for _ in 0..12 {
            send_key(&mut rt, RuneKey::Tab, BARE);
            let after_tab = focused_key(&rt);
            // Frame a second time to verify `sync_focus` does not yank focus away from what Tab landed on.
            rt.frame(0.0);
            assert_eq!(
                focused_key(&rt),
                after_tab,
                "{platform:?}: poll/sync_focus must not hijack Tab target {after_tab:?}"
            );
            match after_tab.as_deref() {
                Some("sidebar-toggle") => {
                    saw_sidebar_toggle = true;
                    saw_non_composer_control = true;
                }
                Some("aside-toggle") => {
                    saw_aside_toggle = true;
                    saw_non_composer_control = true;
                }
                Some(k) if k != "composer" && k != "aside" => {
                    saw_non_composer_control = true;
                }
                _ => {}
            }
        }
        assert!(
            saw_non_composer_control && saw_sidebar_toggle && saw_aside_toggle,
            "{platform:?}: Tab with Full Keyboard Access on reaches toolbar toggles without hijack \
             (sidebar={saw_sidebar_toggle}, aside={saw_aside_toggle})"
        );

        // Walking backward with Shift+Tab from Sidebar search onto toolbar buttons must also never be hijacked.
        send_chord(&mut rt, platform, 'l', false);
        assert!(is_sidebar_search_focused(&rt));
        let shift = Mods {
            shift: true,
            ..BARE
        };
        for _ in 0..4 {
            send_key(&mut rt, RuneKey::Tab, shift);
            let target = focused_key(&rt);
            rt.frame(0.0);
            assert_eq!(
                focused_key(&rt),
                target,
                "{platform:?}: poll/sync_focus must not hijack Shift+Tab target {target:?}"
            );
        }

        // Closing Aside via window narrowing while Aside holds focus rescues focus cleanly to composer.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        let below_all_three = least_width(SIDEBAR.opens_at + ASIDE.opens_at) - 16.0;
        rt.set_viewport((below_all_three, OPENING_SIZE.height), 2.0);
        rt.frame(0.0);
        settled(&mut rt);
        assert!(!rt.state.panes.aside.is_open());
        assert_eq!(
            rt.state.model.key_surface(),
            KeySurface::Composer,
            "{platform:?}: closing Aside via resize rescues model key surface to Composer"
        );
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    }
}

#[test]
fn f6_out_of_open_subagent_picker_closes_picker_and_hands_keys_to_aside_and_sidebar() {
    for platform in Platform::ALL {
        let (mut rt, mut replies, _recorded) = attached_window(platform);
        let now = SessionTimestamp(crate::testing::NOW);
        let parent = fixtures::session();
        let other = fixtures::session();
        let mut p_item = fixtures::listed_at(&parent, "Parent", now);
        let mut o_item = fixtures::listed_at(&other, "Other", now);
        fixtures::summary_of(&mut p_item).updated_at = SessionTimestamp(now.0 - 60_000);
        fixtures::summary_of(&mut o_item).updated_at = SessionTimestamp(now.0 - 120_000);
        let other_ref = SessionReference::new(Outlook::Local, other.id);
        list_sessions(&mut rt, &mut replies, vec![p_item, o_item]);

        let child_id = SessionId::new();
        let parent_ref = open_and_attach(&mut rt, fixtures::snapshot(&parent, "Parent"));
        let tree = tree_with_working_child(&parent, child_id);
        let parent_ref_tree = parent_ref.clone();
        rt.update(move |w, _| fixtures::subagent_tree(w, parent_ref_tree, tree));
        rt.frame(0.0);

        // Open SubagentPicker, then F6 to Aside: picker closes and Aside list keys work immediately.
        press(&mut rt, "composer");
        send_key(&mut rt, RuneKey::Down, BARE);
        assert!(rt.state.model.subagent_picker().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentPicker);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: F6 out of SubagentPicker closes picker"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Aside);
        assert_eq!(focused_key(&rt).as_deref(), Some("aside"));
        // First Down seeds Aside selection on the current Session (parent); second Down moves to the child.
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.model.aside_focus().focused(),
            Some(&shaman_client_model::subagent_picker::AsideItemKey::Session(parent_ref.clone())),
            "{platform:?}: first Aside list key after F6 from SubagentPicker seeds selection"
        );
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.model.aside_focus().focused(),
            Some(
                &shaman_client_model::subagent_picker::AsideItemKey::Session(
                    SessionReference::new(Outlook::Local, child_id)
                )
            ),
            "{platform:?}: Aside list keys walk to child after F6 from SubagentPicker"
        );

        // Return to composer, reopen SubagentPicker, then Shift+F6 to Sidebar: picker closes and Sidebar list keys work.
        press(&mut rt, "composer");
        send_key(&mut rt, RuneKey::Down, BARE);
        assert!(rt.state.model.subagent_picker().is_open());

        send_key(
            &mut rt,
            RuneKey::Function(6),
            Mods {
                shift: true,
                ..BARE
            },
        );
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: Shift+F6 out of SubagentPicker closes picker"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::Sidebar);
        assert!(is_sidebar_search_focused(&rt));
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&parent_ref)
        );
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.active_sidebar_highlight().as_ref(),
            Some(&other_ref),
            "{platform:?}: Sidebar list keys work after Shift+F6 from SubagentPicker"
        );
    }
}

#[test]
fn shift_tab_from_composer_reaches_queued_prompts_and_esc_returns_to_composer() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        let s = fixtures::session();
        let mut snap = fixtures::snapshot(&s, "Queued session");
        let _ = fixtures::still_working(&mut snap);
        let first_id = PromptId::new();
        let second_id = PromptId::new();
        snap.prompts = vec![
            Prompt {
                id: first_id,
                text: "First queued".to_owned(),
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
            },
            Prompt {
                id: second_id,
                text: "Second queued".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                delivery: PromptDelivery::Queue,
                admission_order: PromptOrder(2),
                status: PromptStatus::Pending,
                withdrawal: None,
                author: None,
                taken: None,
                refused_in: None,
            },
        ];
        let _ = open_and_attach(&mut rt, snap);
        press(&mut rt, "composer");
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Shift+Tab from the draft lands directly on the queued Prompts list.
        send_key(
            &mut rt,
            RuneKey::Tab,
            Mods {
                shift: true,
                ..BARE
            },
        );
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(QUEUED_PROMPTS_KEY),
            "{platform:?}: Shift+Tab from composer lands on queued-prompts"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts { selected: first_id }
        );

        // Selected card reveals actions formatted through the one key formatter.
        let (expected_enter, expected_cancel) = match platform {
            Platform::Mac => ("↩", "⌘D"),
            Platform::Windows | Platform::Linux => ("Enter", "Ctrl+D"),
        };
        assert_eq!(
            text_of(&rt, &card_steer_key(first_id)),
            format!("Steer now\n{expected_enter}")
        );
        assert_eq!(text_of(&rt, &card_edit_key(first_id)), "Edit\nE");
        assert_eq!(
            element(&rt, &card_cancel_key(first_id)).help.as_deref(),
            Some(format!("Cancel  {expected_cancel}").as_str())
        );

        // ↓ moves selection to the second card; ↑ moves back; on Mac alone ⌃N/⌃P also step.
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: second_id
            }
        );
        send_key(&mut rt, RuneKey::Up, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts { selected: first_id }
        );
        if platform == Platform::Mac {
            send_key(&mut rt, RuneKey::Command('n'), Mods { ctrl: true, ..BARE });
            assert_eq!(
                rt.state.model.composer_mode(),
                ComposerMode::QueuedPrompts {
                    selected: second_id
                }
            );
            send_key(&mut rt, RuneKey::Command('p'), Mods { ctrl: true, ..BARE });
            assert_eq!(
                rt.state.model.composer_mode(),
                ComposerMode::QueuedPrompts { selected: first_id }
            );
        }

        // Esc exits queued Prompts and returns focus to the composer without arming interrupt.
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(rt.state.model.composer_mode(), ComposerMode::Draft);
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert!(!rt.state.model.interrupt_armed());
    }
}

#[test]
fn restart_dialog_blocks_window_chords_and_formats_keys_through_the_one_formatter() {
    for platform in Platform::ALL {
        let (mut rt, _replies, recorded) = attached_window(platform);
        rt.update(|w, tx| {
            assert!(w.run_command(SemanticCommandId::ServerRestart, tx));
        });
        rt.frame(0.0);
        assert!(rt.state.restart_dialog_open());

        // Window chords do nothing under the Restart confirmation dialog.
        send_chord(&mut rt, platform, 'b', false);
        send_chord(&mut rt, platform, 'b', true);
        send_chord(&mut rt, platform, 'l', false);
        send_chord(&mut rt, platform, 'o', false);
        assert!(rt.state.panes.sidebar.is_open());
        assert!(rt.state.panes.aside.is_open());
        assert!(!rt.state.model.workspace_picker().is_open());

        // Buttons and close icon button print platform-formatted keys.
        let expected_enter = match platform {
            Platform::Mac => "↩",
            Platform::Windows | Platform::Linux => "Enter",
        };
        assert_eq!(
            element(&rt, "restart-server-close").help.as_deref(),
            Some("Close  Esc")
        );
        assert_eq!(text_of(&rt, "restart-server-cancel"), "Cancel\nEsc");
        assert_eq!(
            text_of(&rt, "restart-server-confirm"),
            format!("Restart server\n{expected_enter}")
        );

        // macOS ⌘Q / ⌘W still quit under the dialog; off macOS they never quit.
        let before = *recorded.quits.borrow();
        send_key(&mut rt, RuneKey::Command('q'), primary(platform));
        send_key(&mut rt, RuneKey::Command('w'), primary(platform));
        let expected_delta = if platform == Platform::Mac { 2 } else { 0 };
        assert_eq!(*recorded.quits.borrow() - before, expected_delta);

        // Esc cancels the Restart dialog and returns focus to composer.
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert!(!rt.state.restart_dialog_open());
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    }
}

#[test]
fn f6_out_of_open_subagent_picker_with_standing_notice_lands_and_stays_in_notice_strip() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        let parent = fixtures::session();
        let child_id = SessionId::new();
        let parent_ref = open_and_attach(&mut rt, fixtures::snapshot(&parent, "Parent"));
        let tree = tree_with_working_child(&parent, child_id);
        let parent_ref_tree = parent_ref.clone();
        rt.update(move |w, _| {
            fixtures::subagent_tree(w, parent_ref_tree, tree);
            w.notices.raise(StripNotice {
                kind: StripNoticeKind::Custom("test"),
                id: StripNoticeId::Custom("test", 1),
                severity: NoticeSeverity::Warning,
                text: "Check settings.".to_owned(),
                action: Some(NoticeAction::Custom {
                    label: "Inspect",
                    id: "inspect",
                }),
            });
        });
        rt.frame(0.0);

        // Open SubagentPicker over the composer, then press F6: picker closes and focus lands in NoticeStrip
        // without subagent::poll yanking it back to composer on the same or following frames.
        press(&mut rt, "composer");
        send_key(&mut rt, RuneKey::Down, BARE);
        assert!(rt.state.model.subagent_picker().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentPicker);

        send_key(&mut rt, RuneKey::Function(6), BARE);
        rt.frame(0.0);
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: F6 closes SubagentPicker"
        );
        assert_eq!(
            rt.state.model.key_surface(),
            KeySurface::NoticeStrip,
            "{platform:?}: model surface is NoticeStrip after F6 from SubagentPicker"
        );
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some("notice-strip-action"),
            "{platform:?}: subagent::poll does not yank focus away from NoticeStrip"
        );
    }
}

#[test]
fn subagent_picker_to_queued_prompts_via_shift_tab_and_command_closes_picker_and_drives_queue() {
    for platform in Platform::ALL {
        let (mut rt, _replies, _recorded) = attached_window(platform);
        let parent = fixtures::session();
        let child_id = SessionId::new();
        let mut snap = fixtures::snapshot(&parent, "Parent with queue");
        let _ = fixtures::still_working(&mut snap);
        let first_id = PromptId::new();
        let second_id = PromptId::new();
        snap.prompts = vec![
            Prompt {
                id: first_id,
                text: "First queued".to_owned(),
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
            },
            Prompt {
                id: second_id,
                text: "Second queued".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                delivery: PromptDelivery::Queue,
                admission_order: PromptOrder(2),
                status: PromptStatus::Pending,
                withdrawal: None,
                author: None,
                taken: None,
                refused_in: None,
            },
        ];
        let parent_ref = open_and_attach(&mut rt, snap);
        let tree = tree_with_working_child(&parent, child_id);
        let parent_ref_tree = parent_ref.clone();
        rt.update(move |w, _| fixtures::subagent_tree(w, parent_ref_tree, tree));
        rt.frame(0.0);

        // Path 1: SubagentPicker -> Shift+Tab into queued Prompts.
        press(&mut rt, "composer");
        send_key(&mut rt, RuneKey::Down, BARE);
        assert!(rt.state.model.subagent_picker().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentPicker);

        send_key(
            &mut rt,
            RuneKey::Tab,
            Mods {
                shift: true,
                ..BARE
            },
        );
        rt.frame(0.0);
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: Shift+Tab from SubagentPicker closes picker"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);
        assert_eq!(focused_key(&rt).as_deref(), Some(QUEUED_PROMPTS_KEY));
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: second_id
            },
            "{platform:?}: queue list keys work after Shift+Tab from SubagentPicker"
        );
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);

        // Path 2: SubagentPicker -> QueuedPromptsOpen command.
        send_key(&mut rt, RuneKey::Down, BARE);
        assert!(rt.state.model.subagent_picker().is_open());
        assert_eq!(rt.state.model.key_surface(), KeySurface::SubagentPicker);

        rt.update(|w, tx| {
            assert!(w.run_command(SemanticCommandId::QueuedPromptsOpen, tx));
        });
        rt.frame(0.0);
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: QueuedPromptsOpen from SubagentPicker closes picker"
        );
        assert_eq!(rt.state.model.key_surface(), KeySurface::QueuedPrompts);
        assert_eq!(focused_key(&rt).as_deref(), Some(QUEUED_PROMPTS_KEY));
        send_key(&mut rt, RuneKey::Down, BARE);
        assert_eq!(
            rt.state.model.composer_mode(),
            ComposerMode::QueuedPrompts {
                selected: second_id
            },
            "{platform:?}: queue list keys work after QueuedPromptsOpen from SubagentPicker"
        );
        send_key(&mut rt, RuneKey::Escape, BARE);
        assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
        assert_eq!(rt.state.model.key_surface(), KeySurface::Composer);
    }
}
