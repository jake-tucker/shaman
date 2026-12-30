//! Headless tests for opening a Subagent's Session, the band trail, the Subagent bar, stopping a working Subagent
//! from the Aside, bar, and Subagent Picker, Subagent Interventions, a Sidekick's Subagents, and Aside unified-list
//! keyboard navigation (issue #879).

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::SubagentTreeEvent;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    ActivityStatus, ApprovalSubject, Origin, SessionReference, SessionSnapshot, SessionStanding,
    SessionStatus, SessionTimestamp, SubagentTreeChange, SubagentTreeRevision,
    SubagentTreeSnapshot, Waiting,
};

use super::*;
use crate::approval::{APPROVAL_PANEL_KEY, APPROVAL_WAY_BACK_KEY};
use crate::aside;
use crate::fixtures;
use crate::platform::Platform;
use crate::sessions;
use crate::testing::{
    asked, element, find, hand, opened, pose, press, rect, running, said_by, text_of,
};
use crate::transcript::{LATEST, WORKING_INDICATOR_SUBAGENTS, subagent_intervention_key};
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    cmd: false,
    alt: false,
    ctrl: false,
    logo: false,
};

const CTRL: Mods = Mods { ctrl: true, ..BARE };

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to secondary-press keyed {key:?}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

fn popup_items(rt: &Runtime<Window>) -> Vec<(String, bool)> {
    rt.popup_menu()
        .map(|menu| {
            menu.entries()
                .iter()
                .filter_map(|entry| match entry {
                    rune::PopupEntry::Item(item) => {
                        Some((item.title().to_owned(), item.is_enabled()))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn hand_attached(rt: &mut Runtime<Window>, reference: SessionReference, snapshot: SessionSnapshot) {
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot),
        },
    );
    rt.frame(0.0);
}

fn interrupts(replies: &mut Replies<crate::run::Desktop>) -> Vec<SessionReference> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Model(ClientTransition::InterruptSession { session }) => Some(session),
            _ => None,
        })
        .collect()
}

fn attach_requests(replies: &mut Replies<crate::run::Desktop>) -> Vec<(SessionReference, bool)> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::Attach(session)) => Some((session, false)),
            Ask::Runtime(RuntimeRequest::ViewAndAttach(session)) => Some((session, true)),
            _ => None,
        })
        .collect()
}

struct TreeFixture {
    top: shaman_protocol::Session,
    scout: shaman_protocol::Session,
    tracer: shaman_protocol::Session,
    verifier: shaman_protocol::Session,
    top_ref: SessionReference,
    scout_ref: SessionReference,
    tracer_ref: SessionReference,
    verifier_ref: SessionReference,
    tree: SubagentTreeSnapshot,
}

fn nested_tree_fixture() -> TreeFixture {
    let top = fixtures::session();
    let scout = fixtures::subagent_session(top.id, "claude", Some("claude-sonnet-4-6"));
    let tracer = fixtures::subagent_session(scout.id, "claude", Some("claude-haiku-4-5"));
    let verifier = fixtures::subagent_session(top.id, "claude", Some("claude-sonnet-4-6"));
    let top_ref = SessionReference::new(Origin::Local, top.id);
    let scout_ref = SessionReference::new(Origin::Local, scout.id);
    let tracer_ref = SessionReference::new(Origin::Local, tracer.id);
    let verifier_ref = SessionReference::new(Origin::Local, verifier.id);
    let mut tracer_entry = fixtures::tree_entry(
        tracer.id,
        scout.id,
        0,
        "Tracer",
        "Trace subagent focus transitions",
        ActivityStatus::Active,
        Some("claude-haiku-4-5"),
    );
    tracer_entry.needs_intervention = true;
    tracer_entry.waiting = Waiting {
        approvals: 1,
        questionnaires: 0,
    };
    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &top,
            "Build desktop subagents",
            Some("claude"),
            Some(ActivityStatus::Active),
        ),
        subagents: vec![
            fixtures::tree_entry(
                scout.id,
                top.id,
                0,
                "Scout",
                "Inspect the Aside tree",
                ActivityStatus::Active,
                Some("claude-sonnet-4-6"),
            ),
            tracer_entry,
            fixtures::tree_entry(
                verifier.id,
                top.id,
                1,
                "Verifier",
                "Check cross-platform list keys",
                ActivityStatus::Completed,
                Some("claude-sonnet-4-6"),
            ),
        ],
    };
    TreeFixture {
        top,
        scout,
        tracer,
        verifier,
        top_ref,
        scout_ref,
        tracer_ref,
        verifier_ref,
        tree,
    }
}

fn attach_window(
    listed: Vec<shaman_protocol::SessionListItem>,
    open_snapshot: SessionSnapshot,
    tree: Option<(SessionReference, SubagentTreeSnapshot)>,
) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    rt.update(move |w, _| {
        w.sidebar.clock =
            sessions::Clock::Held(std::rc::Rc::new(std::cell::Cell::new(crate::testing::NOW)));
        fixtures::listing(w, listed);
    });
    rt.frame(0.0);
    let open_ref = SessionReference::new(Origin::Local, open_snapshot.session.id);
    let open_as_subagent = open_snapshot.session.parent.is_some();
    let route_ref = open_ref.clone();
    rt.update(move |w, _| {
        if open_as_subagent {
            w.open_tree_entry(route_ref.clone());
        } else {
            w.open_session(route_ref.clone());
        }
    });
    hand_attached(&mut rt, open_ref.clone(), open_snapshot);
    if let Some((_, snapshot)) = tree {
        hand(
            &mut rt,
            RuntimeEvent::SubagentTree {
                through: open_ref,
                event: SubagentTreeEvent::Snapshot(snapshot),
            },
        );
    }
    rt.frame(0.0);
    let _ = asked(&mut replies);
    (rt, replies)
}

#[test]
fn trail_sidebar_and_aside_highlight_follow_nested_subagents() {
    let f = nested_tree_fixture();
    let other = fixtures::session();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![
        fixtures::standing(
            fixtures::listed_at(&f.top, "Build desktop subagents", now),
            SessionStanding::Working,
            now,
        ),
        fixtures::listed_at(&other, "Unrelated session", now),
    ];

    let mut tracer_snap = fixtures::snapshot(&f.tracer, "Trace subagent focus transitions");
    tracer_snap.session.status = SessionStatus::Active;
    let (tracer_turn, _) = fixtures::still_working(&mut tracer_snap);
    tracer_snap.current_model = Some(fixtures::working_model(
        tracer_turn,
        "claude",
        "claude-haiku-4-5",
    ));

    let (mut rt, mut replies) = attach_window(
        listed,
        tracer_snap,
        Some((f.top_ref.clone(), f.tree.clone())),
    );

    // Band trail shows every ancestor above the nested Subagent, ending in its Title.
    assert!(find(&rt, "band-trail").is_some());
    assert_eq!(text_of(&rt, "band-trail-0"), "Build desktop subagents");
    assert_eq!(text_of(&rt, "band-trail-1"), "Inspect the Aside tree");
    assert_eq!(
        text_of(&rt, "band-title"),
        "Trace subagent focus transitions"
    );

    // Sidebar keeps the top-level Session's row filled (distinct fill from an unopened row).
    let top_row = element(&rt, &sessions::key_of(&f.top_ref));
    let other_row = element(
        &rt,
        &sessions::key_of(&SessionReference::new(Origin::Local, other.id)),
    );
    assert_ne!(
        top_row.fill, other_row.fill,
        "top-level row stays filled while its grandchild Subagent is open"
    );

    // Aside highlights the open Subagent (`tracer`), not the top-level entry.
    let tracer_aside = element(&rt, &aside::entry_key(&f.tracer_ref));
    let scout_aside = element(&rt, &aside::entry_key(&f.scout_ref));
    assert_ne!(
        tracer_aside.fill, scout_aside.fill,
        "Aside moves its highlight to the open Subagent"
    );

    // Clicking the parent crumb in the trail opens `scout` via `Attach` (never `ViewAndAttach`).
    press(&mut rt, "band-trail-1");
    let attaches = attach_requests(&mut replies);
    assert_eq!(
        attaches,
        vec![(f.scout_ref.clone(), false)],
        "opening a Subagent from the trail attaches without marking it Viewed"
    );
    let mut scout_snap = fixtures::snapshot(&f.scout, "Inspect the Aside tree");
    scout_snap.session.status = SessionStatus::Active;
    hand_attached(&mut rt, f.scout_ref.clone(), scout_snap);

    // Trail shortens to `[top]` -> `scout`, Sidebar still fills `top`, Aside moves highlight to `scout`.
    assert_eq!(text_of(&rt, "band-trail-0"), "Build desktop subagents");
    assert!(find(&rt, "band-trail-1").is_none());
    assert_eq!(text_of(&rt, "band-title"), "Inspect the Aside tree");
    assert_ne!(
        element(&rt, &sessions::key_of(&f.top_ref)).fill,
        element(
            &rt,
            &sessions::key_of(&SessionReference::new(Origin::Local, other.id)),
        )
        .fill,
    );
    assert_ne!(
        element(&rt, &aside::entry_key(&f.scout_ref)).fill,
        element(&rt, &aside::entry_key(&f.tracer_ref)).fill,
    );

    // Clicking the top-level crumb returns to the top-level Session via `ViewAndAttach`.
    press(&mut rt, "band-trail-0");
    assert_eq!(
        attach_requests(&mut replies),
        vec![(f.top_ref.clone(), true)]
    );
}

#[test]
fn subagent_bar_reads_fields_hides_composer_and_esc_returns_to_spawner() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];

    let mut scout_snap = fixtures::snapshot(&f.scout, "Inspect the Aside tree");
    scout_snap.session.status = SessionStatus::Active;
    scout_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(20_000)));
    let (scout_turn, _) = fixtures::still_working(&mut scout_snap);
    scout_snap.current_model = Some(fixtures::working_model(
        scout_turn,
        "claude",
        "claude-sonnet-4-6",
    ));

    let (mut rt, mut replies) = attach_window(
        listed,
        scout_snap,
        Some((f.top_ref.clone(), f.tree.clone())),
    );

    // Subagent takes no Prompts and offers no interrupt: no composer, Subagent bar in its place.
    assert!(find(&rt, "composer").is_none());
    assert!(find(&rt, "composer-button").is_none());
    assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    assert!(find(&rt, SUBAGENT_BAR_MARKER_KEY).is_some());
    assert_eq!(text_of(&rt, SUBAGENT_BAR_NAME_KEY), "Scout");
    assert_eq!(text_of(&rt, SUBAGENT_BAR_MODEL_KEY), "claude-sonnet-4-6");
    assert!(
        text_of(&rt, SUBAGENT_BAR_STANDING_KEY).starts_with("Working"),
        "standing: {:?}",
        text_of(&rt, SUBAGENT_BAR_STANDING_KEY)
    );
    assert!(find(&rt, SUBAGENT_BAR_SUBAGENTS_KEY).is_some());
    assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_some());
    assert!(find(&rt, SUBAGENT_BAR_BACK_KEY).is_some());

    // Esc returns to the Session that spawned it, never arming an interrupt.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        interrupts(&mut replies).is_empty(),
        "Esc in a Subagent's Session never interrupts"
    );
    assert_eq!(rt.state.model.open().route(), Some(&f.top_ref));

    // Reopen a settled Subagent (`verifier`): no "Stop" and no "Subagents" (none beneath it work).
    let mut verifier_snap = fixtures::snapshot(&f.verifier, "Check cross-platform list keys");
    fixtures::settled_conversation(&mut verifier_snap, 1);
    rt.update(|w, _| w.open_tree_entry(f.verifier_ref.clone()));
    hand_attached(&mut rt, f.verifier_ref.clone(), verifier_snap);
    let _ = asked(&mut replies);

    assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_none());
    assert!(find(&rt, SUBAGENT_BAR_SUBAGENTS_KEY).is_none());
    assert_eq!(text_of(&rt, SUBAGENT_BAR_STANDING_KEY), "Completed");

    // Clicking "Back" returns to `top`.
    press(&mut rt, SUBAGENT_BAR_BACK_KEY);
    assert_eq!(rt.state.model.open().route(), Some(&f.top_ref));

    // A native Copilot Subagent is not stoppable alone, so its bar hides "Stop".
    let copilot_sub = fixtures::subagent_session(f.top.id, "copilot", Some("gpt-5"));
    let copilot_ref = SessionReference::new(Origin::Local, copilot_sub.id);
    let mut copilot_tree = f.tree.clone();
    copilot_tree.top_level.provider = Some(shaman_protocol::ProviderId::new("copilot"));
    copilot_tree.subagents.push(fixtures::tree_entry(
        copilot_sub.id,
        f.top.id,
        2,
        "CopilotWorker",
        "Native copilot task",
        ActivityStatus::Active,
        Some("gpt-5"),
    ));
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: f.top_ref.clone(),
            event: SubagentTreeEvent::Snapshot(copilot_tree),
        },
    );
    let mut copilot_snap = fixtures::snapshot(&copilot_sub, "Native copilot task");
    copilot_snap.session.status = SessionStatus::Active;
    fixtures::still_working(&mut copilot_snap);
    rt.update(|w, _| w.open_tree_entry(copilot_ref.clone()));
    hand_attached(&mut rt, copilot_ref, copilot_snap);
    assert!(
        find(&rt, SUBAGENT_BAR_STOP_KEY).is_none(),
        "native Copilot Subagent offers no Stop button"
    );
}

#[test]
fn stopping_working_subagent_from_aside_bar_and_picker_never_asks_and_transcript_row_does_not_stop()
{
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];

    let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
    top_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
    let working = fixtures::turn(shaman_protocol::TurnStatus::Active);
    let turn_id = working.id;
    fixtures::say(
        &mut top_snap,
        turn_id,
        shaman_protocol::MessageRole::User,
        shaman_protocol::MessageStatus::Completed,
        "Inspect the Aside tree",
    );
    let scout_act_id = fixtures::act(
        &mut top_snap,
        fixtures::subagent_activity(
            turn_id,
            f.scout.id,
            "Scout",
            "Inspect the Aside tree",
            ActivityStatus::Active,
            Some("claude-sonnet-4-6"),
            false,
        ),
    );
    top_snap.turns.push(working);
    top_snap.session.status = SessionStatus::Active;

    let (mut rt, mut replies) =
        attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));

    // 1. Stop from Aside entry secondary-press menu: immediate InterruptSession, never asks first.
    secondary_press(&mut rt, &aside::entry_key(&f.scout_ref));
    assert_eq!(
        popup_items(&rt),
        vec![(aside::STOP_SUBAGENT.1.to_owned(), true)]
    );
    rt.resolve_popup(Some(aside::STOP_SUBAGENT.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(interrupts(&mut replies), vec![f.scout_ref.clone()]);

    // 2. Stop from Subagent Picker (both button and keyboard X): immediate InterruptSession.
    press(&mut rt, WORKING_INDICATOR_SUBAGENTS);
    assert!(rt.state.model.subagent_picker().is_open());
    press(&mut rt, &picker_stop_key(&f.tracer_ref));
    assert_eq!(interrupts(&mut replies), vec![f.tracer_ref.clone()]);

    // Keyboard X on selected picker row (`scout` is first) stops immediately.
    send_key(&mut rt, Key::Text("x".to_owned()), BARE);
    assert_eq!(interrupts(&mut replies), vec![f.scout_ref.clone()]);

    // Close picker to check Transcript Subagent row: it opens `scout` and NEVER stops it.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.subagent_picker().is_open());
    let row_key = UnitKey::Subagent {
        row: scout_act_id,
        session_id: f.scout.id,
    }
    .to_string();
    rt.update(move |w, _| w.toggle_turn(turn_id));
    rt.frame(0.0);
    let row_text = said_by(&rt, &row_key).unwrap_or_default();
    assert!(
        !row_text.contains("Stop"),
        "Transcript Subagent row carries no Stop control: {row_text:?}"
    );
    press(&mut rt, &row_key);
    assert!(
        interrupts(&mut replies).is_empty(),
        "pressing a Subagent's Transcript row does not stop it"
    );
    assert_eq!(rt.state.model.open().route(), Some(&f.scout_ref));

    // Attach `scout` and stop from the Subagent bar (way #3): immediate InterruptSession.
    let mut scout_snap = fixtures::snapshot(&f.scout, "Inspect the Aside tree");
    scout_snap.session.status = SessionStatus::Active;
    fixtures::still_working(&mut scout_snap);
    hand_attached(&mut rt, f.scout_ref.clone(), scout_snap);
    let _ = asked(&mut replies);

    press(&mut rt, SUBAGENT_BAR_STOP_KEY);
    assert_eq!(interrupts(&mut replies), vec![f.scout_ref.clone()]);

    // Server cascades the stop to both `scout` and the `tracer` it spawned -> both settle, bar hides Stop & Subagents.
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: f.top_ref.clone(),
            event: SubagentTreeEvent::Changed(SubagentTreeChange::SubagentWorkingChanged {
                session_id: f.scout.id,
                status: ActivityStatus::Interrupted,
                worked_ms: Some(15_000),
                working_since: None,
                monitoring_since: None,
            }),
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: f.top_ref.clone(),
            event: SubagentTreeEvent::Changed(SubagentTreeChange::SubagentWorkingChanged {
                session_id: f.tracer.id,
                status: ActivityStatus::Interrupted,
                worked_ms: Some(8_000),
                working_since: None,
                monitoring_since: None,
            }),
        },
    );
    rt.frame(0.0);
    assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_none());
    assert!(find(&rt, SUBAGENT_BAR_SUBAGENTS_KEY).is_none());
    secondary_press(&mut rt, &aside::entry_key(&f.scout_ref));
    assert!(rt.popup_menu().is_none());
    secondary_press(&mut rt, &aside::entry_key(&f.tracer_ref));
    assert!(rt.popup_menu().is_none());
}

#[test]
fn a_narrow_working_line_keeps_both_actions_and_drops_the_latest_shortcut() {
    let mut rt = opened().rt;
    pose(&mut rt, "transcript-reading-back");
    rt.update(|w, _| w.platform = Platform::Windows);
    for width in [530.0, 480.0] {
        rt.set_viewport((width, 700.0), 2.0);
        for _ in 0..10 {
            rt.frame(0.1);
        }
        let subagents = rect(&rt, WORKING_INDICATOR_SUBAGENTS);
        let latest = rect(&rt, LATEST);
        let detail = element(&rt, "working-indicator-detail");
        assert_eq!(text_of(&rt, "working-indicator-label"), "Working");
        assert!(
            detail.text_cut,
            "model name yields first at {width}: {:?}",
            detail.text
        );
        assert!(detail.rect[2] > 50.0, "room for the clock at {width}");
        assert!(subagents.right() <= latest.x && latest.right() <= width);
        assert_eq!(subagents.y, latest.y);
        if width > 480.0 {
            assert!(text_of(&rt, LATEST).contains("Ctrl+End"));
        } else {
            assert_eq!(text_of(&rt, LATEST), "Latest ↓");
        }
    }
    press(&mut rt, WORKING_INDICATOR_SUBAGENTS);
    assert!(rt.state.model.subagent_picker().is_open());
}

#[test]
fn subagent_picker_docks_opens_from_all_entries_and_honors_platform_list_keys() {
    for platform in Platform::ALL {
        let f = nested_tree_fixture();
        let now = SessionTimestamp(crate::testing::NOW);
        let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
        let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
        top_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
        fixtures::still_working(&mut top_snap);

        let (mut rt, mut replies) =
            attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));
        rt.update(move |w, _| {
            w.platform = platform;
            w.composer.focused = true;
        });
        rt.frame(0.0);

        // Non-empty composer does NOT open the picker on ↓.
        rt.update(|w, _| {
            w.composer.insert("draft text");
            w.composed();
        });
        rt.frame(0.0);
        send_key(&mut rt, Key::Down, BARE);
        assert!(
            !rt.state.model.subagent_picker().is_open(),
            "{platform:?}: ↓ with text does not open picker"
        );

        // Empty composer opens the picker on ↓.
        rt.update(|w, _| {
            w.composer = rune::TextEdit::new("");
            w.composer.focused = true;
            w.composed();
        });
        rt.frame(0.0);
        send_key(&mut rt, Key::Down, BARE);
        assert!(
            rt.state.model.subagent_picker().is_open(),
            "{platform:?}: ↓ from empty composer opens picker"
        );

        // Docked directly above the composer, listing working entries in spawn tree order (`scout` then `tracer`).
        for _ in 0..6 {
            rt.frame(0.25);
        }
        let picker_rect = rect(&rt, SUBAGENT_PICKER_KEY);
        let composer_rect = rect(&rt, "composer-foot");
        assert!(
            picker_rect.bottom() <= composer_rect.y + 1.0,
            "{platform:?}: picker docks over composer (picker={picker_rect:?}, composer={composer_rect:?})"
        );
        assert!(find(&rt, &picker_row_key(&f.scout_ref)).is_some());
        assert!(find(&rt, &picker_row_key(&f.tracer_ref)).is_some());
        assert!(
            find(&rt, &picker_row_key(&f.verifier_ref)).is_none(),
            "settled Subagents are not listed in Subagent Picker"
        );
        assert_eq!(
            rt.state.model.subagent_picker().selected(),
            Some(&f.scout_ref)
        );

        // Arrow keys move on every platform.
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            rt.state.model.subagent_picker().selected(),
            Some(&f.tracer_ref),
            "{platform:?}: ↓ moves to child"
        );
        send_key(&mut rt, Key::Up, BARE);
        assert_eq!(
            rt.state.model.subagent_picker().selected(),
            Some(&f.scout_ref),
            "{platform:?}: ↑ moves back"
        );

        // ⌃N / ⌃P move on Mac only; off Mac, Ctrl+P does not move picker selection.
        send_key(&mut rt, Key::Command('p'), CTRL);
        if platform == Platform::Mac {
            assert_eq!(
                rt.state.model.subagent_picker().selected(),
                Some(&f.tracer_ref),
                "Mac: ⌃P moves up (wrapping)"
            );
            send_key(&mut rt, Key::Command('n'), CTRL);
            assert_eq!(
                rt.state.model.subagent_picker().selected(),
                Some(&f.scout_ref),
                "Mac: ⌃N moves down"
            );
        } else {
            assert_eq!(
                rt.state.model.subagent_picker().selected(),
                Some(&f.scout_ref),
                "{platform:?}: Ctrl+P is not a list key off Mac"
            );
        }

        // Esc shuts the picker and returns focus to the composer.
        send_key(&mut rt, Key::Escape, BARE);
        assert!(!rt.state.model.subagent_picker().is_open());
        assert!(rt.state.composer.focused);

        // Opens from "Subagents" on Working Indicator, Return opens selected Subagent.
        press(&mut rt, WORKING_INDICATOR_SUBAGENTS);
        assert!(rt.state.model.subagent_picker().is_open());
        send_key(&mut rt, Key::Enter, BARE);
        assert!(!rt.state.model.subagent_picker().is_open());
        assert_eq!(rt.state.model.open().route(), Some(&f.scout_ref));

        // Attach `scout` and open picker from "Subagents" on the Subagent bar.
        let mut scout_snap = fixtures::snapshot(&f.scout, "Inspect the Aside tree");
        scout_snap.session.status = SessionStatus::Active;
        fixtures::still_working(&mut scout_snap);
        hand_attached(&mut rt, f.scout_ref.clone(), scout_snap);
        let _ = asked(&mut replies);

        press(&mut rt, SUBAGENT_BAR_SUBAGENTS_KEY);
        assert!(rt.state.model.subagent_picker().is_open());
        assert_eq!(
            rt.state.model.subagent_picker().selected(),
            Some(&f.tracer_ref),
            "in Scout's Session, picker lists only what works beneath Scout"
        );
        send_key(&mut rt, Key::Escape, BARE);
        assert!(!rt.state.model.subagent_picker().is_open());
    }
}

#[test]
fn subagent_intervention_marks_aside_and_transcript_row_and_presents_in_bars_place() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];

    let mut scout_snap = fixtures::snapshot(&f.scout, "Inspect the Aside tree");
    scout_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
    let working = fixtures::turn(shaman_protocol::TurnStatus::Active);
    let turn_id = working.id;
    fixtures::say(
        &mut scout_snap,
        turn_id,
        shaman_protocol::MessageRole::User,
        shaman_protocol::MessageStatus::Completed,
        "Trace focus",
    );
    let tracer_act_id = fixtures::act(
        &mut scout_snap,
        fixtures::subagent_activity(
            turn_id,
            f.tracer.id,
            "Tracer",
            "Trace subagent focus transitions",
            ActivityStatus::Active,
            Some("claude-haiku-4-5"),
            false,
        ),
    );
    scout_snap.turns.push(working);
    scout_snap.session.status = SessionStatus::Active;
    scout_snap
        .subagent_interventions
        .push(fixtures::subagent_pending_intervention(
            f.tracer.id,
            f.tracer.id,
        ));

    let (mut rt, _replies) = attach_window(
        listed,
        scout_snap,
        Some((f.top_ref.clone(), f.tree.clone())),
    );

    // Aside entry and Transcript row both say what waits: an Approval.
    assert_eq!(
        text_of(&rt, &aside::intervention_key(&f.tracer_ref)),
        "Needs approval"
    );
    rt.update(move |w, _| w.toggle_turn(turn_id));
    rt.frame(0.0);
    let transcript_row_key = UnitKey::Subagent {
        row: tracer_act_id,
        session_id: f.tracer.id,
    }
    .to_string();
    assert_eq!(
        text_of(&rt, &subagent_intervention_key(&transcript_row_key)),
        "Needs approval"
    );

    // Opening `tracer` presents its pending Approval at the foot in the Subagent bar's place.
    press(&mut rt, &aside::entry_key(&f.tracer_ref));
    let mut tracer_snap = fixtures::snapshot(&f.tracer, "Trace subagent focus transitions");
    let (tracer_turn, _) = fixtures::still_working(&mut tracer_snap);
    fixtures::pending_approval(
        &mut tracer_snap,
        tracer_turn,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: Some(fixtures::workspace()),
            actions: Vec::new(),
        },
        None,
        Some("Run tests"),
    );
    hand_attached(&mut rt, f.tracer_ref.clone(), tracer_snap);

    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "Approval stands at the foot once the Subagent's Session is opened"
    );
    assert!(
        find(&rt, SUBAGENT_BAR_KEY).is_none(),
        "Approval takes the Subagent bar's place"
    );
    assert!(find(&rt, "composer").is_none());

    // Dismissing Approval brings back the Subagent bar with the way-back link; next Esc leaves the Subagent.
    rt.frame(0.3);
    send_key(&mut rt, Key::Escape, BARE);
    assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
    assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    assert!(find(&rt, APPROVAL_WAY_BACK_KEY).is_some());

    send_key(&mut rt, Key::Escape, BARE);
    assert_eq!(rt.state.model.open().route(), Some(&f.scout_ref));
}

/// A Sidekick's Session presents its Subagents as any Session does: the Aside is headed `"Subagents"` and lists only
/// the Subagents it spawned, the Subagent Picker offers only those, and another Session listed beside it in the Sidebar
/// opens as a row of its own, with a tree of its own.
#[test]
fn a_sidekicks_session_presents_its_subagents_as_any_session_does() {
    let now = SessionTimestamp(crate::testing::NOW);
    let sidekick = fixtures::session();
    let subagent = fixtures::subagent_session(sidekick.id, "claude", Some("claude-sonnet-4-6"));
    let began = fixtures::session();
    let acted_on = fixtures::session();

    let sidekick_ref = SessionReference::new(Origin::Local, sidekick.id);
    let subagent_ref = SessionReference::new(Origin::Local, subagent.id);
    let began_ref = SessionReference::new(Origin::Local, began.id);
    let acted_on_ref = SessionReference::new(Origin::Local, acted_on.id);

    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &sidekick,
            "Sidekick",
            Some("claude"),
            Some(ActivityStatus::Active),
        ),
        subagents: vec![fixtures::tree_entry(
            subagent.id,
            sidekick.id,
            0,
            "Scout",
            "Check open issues",
            ActivityStatus::Active,
            Some("claude-sonnet-4-6"),
        )],
    };

    let listed = vec![
        fixtures::standing(
            fixtures::listed_at(&sidekick, "Sidekick", now),
            SessionStanding::Working,
            now,
        ),
        fixtures::standing(
            fixtures::listed_at(&began, "Refactor client tree", now),
            SessionStanding::Working,
            now,
        ),
        fixtures::listed_at(&acted_on, "Triage flaky test", now),
    ];

    let mut sidekick_snap = fixtures::snapshot(&sidekick, "Sidekick");
    sidekick_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
    fixtures::still_working(&mut sidekick_snap);

    let (mut rt, mut replies) =
        attach_window(listed, sidekick_snap, Some((sidekick_ref.clone(), tree)));

    assert_eq!(text_of(&rt, "aside-subagents-header"), "Subagents");
    assert!(find(&rt, &aside::entry_key(&subagent_ref)).is_some());
    assert!(
        find(&rt, &aside::entry_key(&began_ref)).is_none()
            && find(&rt, &aside::entry_key(&acted_on_ref)).is_none(),
        "the other sessions listed have no entry beneath it"
    );

    press(&mut rt, WORKING_INDICATOR_SUBAGENTS);
    assert!(rt.state.model.subagent_picker().is_open());
    assert_eq!(
        element(&rt, SUBAGENT_PICKER_KEY).label.as_deref(),
        Some("Subagents")
    );
    assert!(find(&rt, &picker_row_key(&subagent_ref)).is_some());
    assert!(
        find(&rt, &picker_row_key(&began_ref)).is_none()
            && find(&rt, &picker_row_key(&acted_on_ref)).is_none(),
        "only its own working subagents are the picker's to offer"
    );
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.subagent_picker().is_open());

    // Another Session stands in the Sidebar as a row of its own.
    assert!(find(&rt, &sessions::key_of(&began_ref)).is_some());

    // Opened, it heads a tree of its own.
    press(&mut rt, &sessions::key_of(&began_ref));
    let _ = asked(&mut replies);
    let mut began_snap = fixtures::snapshot(&began, "Refactor client tree");
    fixtures::still_working(&mut began_snap);
    hand_attached(&mut rt, began_ref.clone(), began_snap);
    assert_eq!(text_of(&rt, "band-title"), "Refactor client tree");
    assert_eq!(
        rt.state.model.subagent_tree_request(),
        Some(began_ref.clone()),
        "it asks for its own tree rather than standing in the sidekick's"
    );
    assert_ne!(
        element(&rt, &sessions::key_of(&began_ref)).fill,
        element(&rt, &sessions::key_of(&sidekick_ref)).fill,
        "its own sidebar row is filled, not the sidekick's"
    );
}

#[test]
fn aside_unified_list_walks_with_list_keys_opens_stops_and_esc_returns_to_composer() {
    for platform in Platform::ALL {
        let f = nested_tree_fixture();
        let now = SessionTimestamp(crate::testing::NOW);
        let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
        let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
        top_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
        fixtures::still_working(&mut top_snap);

        let (mut rt, mut replies) =
            attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));
        rt.update(move |w, tx| {
            w.platform = platform;
            w.focus_aside(tx);
        });
        rt.frame(0.0);

        assert!(rt.state.aside_focused);
        // Seeded on open Session (`top`), moving ↓ walks to `scout`, then `tracer`.
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            rt.state.model.aside_focus().focused(),
            Some(&shaman_client_model::subagent_picker::AsideItemKey::Session(f.scout_ref.clone())),
            "{platform:?}: ↓ moves to Scout"
        );

        // X stops the focused working Subagent immediately.
        send_key(&mut rt, Key::Text("x".to_owned()), BARE);
        assert_eq!(
            interrupts(&mut replies),
            vec![f.scout_ref.clone()],
            "{platform:?}: X stops focused entry"
        );

        // ↓ moves to `tracer`; ⌃P on Mac alone moves back to `scout`.
        send_key(&mut rt, Key::Down, BARE);
        assert_eq!(
            rt.state.model.aside_focus().focused(),
            Some(
                &shaman_client_model::subagent_picker::AsideItemKey::Session(f.tracer_ref.clone())
            )
        );
        send_key(&mut rt, Key::Command('p'), CTRL);
        if platform == Platform::Mac {
            assert_eq!(
                rt.state.model.aside_focus().focused(),
                Some(
                    &shaman_client_model::subagent_picker::AsideItemKey::Session(
                        f.scout_ref.clone()
                    )
                ),
                "Mac: ⌃P walks up"
            );
        } else {
            assert_eq!(
                rt.state.model.aside_focus().focused(),
                Some(
                    &shaman_client_model::subagent_picker::AsideItemKey::Session(
                        f.tracer_ref.clone()
                    )
                ),
                "{platform:?}: Ctrl+P does not walk Aside off Mac"
            );
        }

        // Esc returns focus to the composer.
        send_key(&mut rt, Key::Escape, BARE);
        assert!(!rt.state.aside_focused);
        assert!(rt.state.composer.focused);

        // Refocus Aside, walk to `scout`, press Return to open it.
        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        send_key(&mut rt, Key::Down, BARE);
        send_key(&mut rt, Key::Enter, BARE);
        assert!(!rt.state.aside_focused);
        assert_eq!(rt.state.model.open().route(), Some(&f.scout_ref));
    }
}

/// A settled Subagent whose Watches run on reads in the Aside as a working one does but for its words, the Session
/// above it says how many it waits for, and each can be stopped.
#[test]
fn a_monitoring_subagent_reads_as_a_working_one_does_and_is_counted_and_stopped() {
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    pose(&mut rt, "subagent-monitoring");

    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        "Waiting for 2 subagents"
    );
    assert_eq!(text_of(&rt, "aside-subagents-active"), "(2 monitoring)");

    let open = rt.state.model.open().route().expect("a Session is open");
    let shaman_client_model::subagent_tree::SubagentTreeStatus::Ready(tree) = rt
        .state
        .model
        .subagent_tree()
        .status(open, std::time::Instant::now())
    else {
        panic!("the tree has arrived");
    };
    let entries = tree
        .depth_first()
        .iter()
        .map(|entry| SessionReference::new(Origin::Local, entry.node.session_id))
        .collect::<Vec<_>>();
    let [scout, tracer, verifier] = &entries[..] else {
        panic!("the tree holds three Subagents: {entries:?}");
    };
    let said = |rt: &Runtime<Window>, reference| {
        said_by(rt, &aside::entry_key(reference)).unwrap_or_default()
    };
    let monitoring = said(&rt, scout);
    assert!(monitoring.contains("Monitoring 31m"), "{monitoring:?}");
    let failed = said(&rt, tracer);
    assert!(
        failed.contains("Failed") && failed.contains("Monitoring 2m"),
        "one that failed says so still: {failed:?}"
    );
    let settled = said(&rt, verifier);
    assert!(!settled.contains("Monitoring"), "{settled:?}");

    secondary_press(&mut rt, &aside::entry_key(scout));
    assert_eq!(
        popup_items(&rt),
        vec![(aside::STOP_SUBAGENT.1.to_owned(), true)]
    );
    rt.resolve_popup(Some(aside::STOP_SUBAGENT.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(interrupts(&mut replies), vec![scout.clone()]);
}

#[test]
fn subagent_debug_scenes_draw_cleanly() {
    for scene in [
        "subagent-session",
        "subagent-intervention",
        "subagent-picker",
        "subagent-monitoring",
        "sidekick-subagent-picker",
        "subagent-remote-tree",
        "subagent-remote-open",
        "subagent-remote-unreachable",
        "subagent-from-peer",
    ] {
        let mut rt = opened().rt;
        pose(&mut rt, scene);
        assert!(
            rect(&rt, "window").w > 0.0,
            "{scene}: window draws with positive width"
        );
        assert!(find(&rt, "aside").is_some(), "{scene}: Aside draws cleanly");
    }
}

fn primary_mods(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods { cmd: true, ..BARE },
        Platform::Windows | Platform::Linux => Mods { ctrl: true, ..BARE },
    }
}

#[test]
fn leaving_aside_by_clicking_composer_unblocks_arriving_approval() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
    let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
    let (turn_id, _) = fixtures::still_working(&mut top_snap);

    let (mut rt, _replies) = attach_window(
        listed,
        top_snap.clone(),
        Some((f.top_ref.clone(), f.tree.clone())),
    );

    // Focus the Aside, then click back into the composer without pressing Esc.
    rt.update(|w, tx| w.focus_aside(tx));
    rt.frame(0.0);
    assert!(rt.state.aside_focused);

    press(&mut rt, "composer-box");
    assert!(!rt.state.aside_focused);
    assert!(rt.state.composer.focused);

    // An arriving Approval is no longer blocked by stale `aside_focused` and presents at the foot.
    let mut updated = top_snap;
    fixtures::pending_approval(
        &mut updated,
        turn_id,
        ApprovalSubject::Command {
            command: "cargo test".to_owned(),
            cwd: Some(fixtures::workspace()),
            actions: Vec::new(),
        },
        None,
        Some("Run verification"),
    );
    hand_attached(&mut rt, f.top_ref.clone(), updated);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "Approval presents after clicking composer out of Aside"
    );
}

#[test]
fn primary_i_from_aside_opens_approval_and_dismiss_restores_composer() {
    for platform in Platform::ALL {
        let f = nested_tree_fixture();
        let now = SessionTimestamp(crate::testing::NOW);
        let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
        let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
        let (turn_id, _) = fixtures::still_working(&mut top_snap);
        fixtures::pending_approval(
            &mut top_snap,
            turn_id,
            ApprovalSubject::Command {
                command: "cargo test".to_owned(),
                cwd: Some(fixtures::workspace()),
                actions: Vec::new(),
            },
            None,
            Some("Run verification"),
        );

        let (mut rt, _replies) =
            attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));
        rt.update(move |w, _| w.platform = platform);
        rt.frame(0.3);
        // Dismiss once so it sits pending on the way-back line, then move focus to Aside.
        send_key(&mut rt, Key::Escape, BARE);
        assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());

        rt.update(|w, tx| w.focus_aside(tx));
        rt.frame(0.0);
        assert!(rt.state.aside_focused);

        // ⌘I / Ctrl+I opens the pending Approval and clears `aside_focused`.
        send_key(&mut rt, Key::Command('i'), primary_mods(platform));
        assert!(
            find(&rt, APPROVAL_PANEL_KEY).is_some(),
            "{platform:?}: primary+I opens Approval from Aside"
        );
        assert!(!rt.state.aside_focused);

        // Dismissing the Approval restores focus cleanly to the composer.
        rt.frame(0.3);
        send_key(&mut rt, Key::Escape, BARE);
        assert!(find(&rt, APPROVAL_PANEL_KEY).is_none());
        assert!(!rt.state.aside_focused);
        assert!(
            rt.state.composer.focused,
            "{platform:?}: dismissing Approval restores focus to composer"
        );
    }
}

#[test]
fn hiding_aside_while_focused_clears_aside_focus_and_returns_to_composer() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
    let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
    fixtures::still_working(&mut top_snap);

    let (mut rt, _replies) =
        attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));

    rt.update(|w, tx| w.focus_aside(tx));
    rt.frame(0.0);
    assert!(rt.state.aside_focused);

    press(&mut rt, "aside-toggle");
    assert!(!rt.state.panes.aside.is_open());
    assert!(!rt.state.aside_focused);
    assert!(rt.state.composer.focused);
}

#[test]
fn aside_return_and_x_seed_focus_when_entered_directly() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
    let mut scout_snap = fixtures::snapshot(&f.scout, "Inspect the Aside tree");
    scout_snap.session.status = SessionStatus::Active;
    fixtures::still_working(&mut scout_snap);

    let (mut rt, mut replies) = attach_window(
        listed,
        scout_snap,
        Some((f.scout_ref.clone(), f.tree.clone())),
    );

    // Focus the Aside element directly (as Tab/F6 would) without calling `focus_aside`.
    rt.update(|w, tx| {
        w.model.aside_focus_mut().clear();
        w.aside_focused = false;
        tx.focus_when_shown("aside", false);
    });
    rt.frame(0.0);
    assert!(rt.state.model.aside_focus().focused().is_none());

    // Pressing X seeds focus on the open Session (`scout`), marks Aside focused, and stops it immediately.
    send_key(&mut rt, Key::Text("x".to_owned()), BARE);
    assert!(rt.state.aside_focused);
    assert!(!rt.state.composer.focused);
    assert_eq!(interrupts(&mut replies), vec![f.scout_ref.clone()]);
}

#[test]
fn retrying_failed_subagent_open_and_reconnecting_while_loading_use_attach() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
    let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
    fixtures::still_working(&mut top_snap);

    let (mut rt, mut replies) =
        attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));

    // Open `scout` from Aside, then fail attach before snapshot arrives.
    press(&mut rt, &aside::entry_key(&f.scout_ref));
    assert_eq!(
        attach_requests(&mut replies),
        vec![(f.scout_ref.clone(), false)]
    );
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference: f.scout_ref.clone(),
            failure: shaman_client_model::session::AttachFailure::other("transient read error"),
        },
    );
    rt.frame(0.0);

    // Pressing "Try again" retries with `Attach`, never `ViewAndAttach`.
    press(&mut rt, "opening-retry");
    assert_eq!(
        attach_requests(&mut replies),
        vec![(f.scout_ref.clone(), false)],
        "retrying a failed Subagent open uses Attach"
    );

    // Reconnecting while `scout` is still loading also re-attaches with `Attach`.
    let (replier, mut reconnected_replies) = shaman_client_runtime::replies();
    rt.update(move |w, _| {
        w.end_run();
        w.begin_run(replier);
    });
    rt.frame(0.0);
    assert_eq!(
        attach_requests(&mut reconnected_replies),
        vec![(f.scout_ref.clone(), false)],
        "reconnecting while a Subagent is loading uses Attach"
    );
}

#[test]
fn closing_overlay_over_open_subagent_picker_restores_picker_focus() {
    let f = nested_tree_fixture();
    let now = SessionTimestamp(crate::testing::NOW);
    let listed = vec![fixtures::listed_at(&f.top, "Build desktop subagents", now)];
    let mut top_snap = fixtures::snapshot(&f.top, "Build desktop subagents");
    top_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
    fixtures::still_working(&mut top_snap);

    let (mut rt, _replies) =
        attach_window(listed, top_snap, Some((f.top_ref.clone(), f.tree.clone())));

    // Open the Subagent Picker; `scout` is initially selected.
    press(&mut rt, WORKING_INDICATOR_SUBAGENTS);
    assert!(rt.state.model.subagent_picker().is_open());
    assert_eq!(
        rt.state.model.subagent_picker().selected(),
        Some(&f.scout_ref)
    );

    // Open an overlay (Workspace Picker) on top of the open Subagent Picker.
    rt.update(|w, _| w.open_workspace_picker());
    rt.frame(0.0);
    assert!(rt.state.has_picker_open());
    assert!(rt.state.model.subagent_picker().is_open());
    assert!(!rt.state.subagent_focus.picker_was_open);

    // Close the Workspace Picker with Esc -> focus returns to the Subagent Picker beneath it.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.has_picker_open());
    assert!(rt.state.model.subagent_picker().is_open());
    assert!(rt.state.subagent_focus.picker_was_open);

    // Keys go straight back to the Subagent Picker (↓ moves selection to `tracer`, Esc shuts it).
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(
        rt.state.model.subagent_picker().selected(),
        Some(&f.tracer_ref),
        "Subagent Picker regains focus after overlay closes"
    );
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.subagent_picker().is_open());
}

#[test]
fn removing_remote_landing_while_aside_focused_clears_aside_focus_on_local_landing() {
    let now = SessionTimestamp(crate::testing::NOW);
    let studio = Origin::Remote("studio".to_owned());
    let top = fixtures::session();
    let scout = fixtures::subagent_session(top.id, "claude", Some("claude-sonnet-4-6"));
    let top_ref = SessionReference::new(studio.clone(), top.id);

    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    hand(
        &mut rt,
        RuntimeEvent::Lifecycle(shaman_client_model::events::ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
        ])),
    );
    rt.update(|w, _| {
        w.move_landing(studio.clone());
    });
    rt.frame(0.0);
    let top_item = fixtures::listed_at(&top, "Studio work", now);
    rt.update(|w, _| {
        fixtures::listing(w, vec![top_item]);
        w.open_session(top_ref.clone());
    });
    let mut top_snap = fixtures::snapshot(&top, "Studio work");
    fixtures::still_working(&mut top_snap);
    hand_attached(&mut rt, top_ref.clone(), top_snap);
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: top_ref.clone(),
            event: SubagentTreeEvent::Snapshot(SubagentTreeSnapshot {
                revision: SubagentTreeRevision::INITIAL,
                top_level: fixtures::tree_top_level(
                    &top,
                    "Studio work",
                    Some("claude"),
                    Some(ActivityStatus::Active),
                ),
                subagents: vec![fixtures::tree_entry(
                    scout.id,
                    top.id,
                    0,
                    "Scout",
                    "Inspect studio",
                    ActivityStatus::Active,
                    Some("claude-sonnet-4-6"),
                )],
            }),
        },
    );
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // Focus the Aside on the Remote Session, then remove `studio`.
    rt.update(|w, tx| w.focus_aside(tx));
    rt.frame(0.0);
    assert!(rt.state.aside_focused);

    hand(
        &mut rt,
        RuntimeEvent::Lifecycle(shaman_client_model::events::ManagedEvent::Remotes(
            Vec::new(),
        )),
    );
    rt.frame(0.0);

    assert_eq!(*rt.state.model.landing_origin(), Origin::Local);
    assert!(rt.state.model.open().route().is_none());
    assert!(
        !rt.state.aside_focused,
        "removing a Landing on a Remote clears aside_focused on Local Landing"
    );
    assert!(
        rt.state.composer.focused,
        "composer gains focus on this machine's landing after its remote is removed"
    );
}

#[test]
fn switching_between_subagents_keeps_subagent_bar_mounted_without_flashing_composer() {
    let f = nested_tree_fixture();
    let mut rt = opened().rt;
    let mut replies = running(&mut rt);
    rt.update({
        let top_ref = f.top_ref.clone();
        move |w, _| w.open_session(top_ref)
    });
    hand_attached(
        &mut rt,
        f.top_ref.clone(),
        fixtures::snapshot(&f.top, "Build desktop subagents"),
    );
    hand(
        &mut rt,
        RuntimeEvent::SubagentTree {
            through: f.top_ref.clone(),
            event: SubagentTreeEvent::Snapshot(f.tree.clone()),
        },
    );
    rt.frame(0.0);
    let _ = asked(&mut replies);

    // 1. Open and hydrate Scout.
    rt.update({
        let scout_ref = f.scout_ref.clone();
        move |w, _| w.open_tree_entry(scout_ref)
    });
    hand_attached(
        &mut rt,
        f.scout_ref.clone(),
        fixtures::snapshot(&f.scout, "Inspect the Aside tree"),
    );
    assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    assert!(find(&rt, "composer").is_none());
    assert_eq!(text_of(&rt, SUBAGENT_BAR_NAME_KEY), "Scout");

    // 2. Switch to unvisited Tracer — before SessionAttached arrives, Subagent bar stays mounted (no composer flash).
    rt.update({
        let tracer_ref = f.tracer_ref.clone();
        move |w, _| w.open_tree_entry(tracer_ref)
    });
    rt.frame(0.0);
    assert!(
        find(&rt, SUBAGENT_BAR_KEY).is_some(),
        "subagent bar must stay mounted while switching to another subagent"
    );
    assert!(
        find(&rt, "composer").is_none(),
        "composer must not flash when switching between subagents"
    );

    // 3. Hydrate Tracer, then switch back to visited Scout — Scout's cached bar appears on frame 0.
    hand_attached(
        &mut rt,
        f.tracer_ref.clone(),
        fixtures::snapshot(&f.tracer, "Trace subagent focus transitions"),
    );
    assert_eq!(text_of(&rt, SUBAGENT_BAR_NAME_KEY), "Tracer");

    rt.update({
        let scout_ref = f.scout_ref.clone();
        move |w, _| w.open_tree_entry(scout_ref)
    });
    rt.frame(0.0);
    assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    assert!(find(&rt, "composer").is_none());
    assert_eq!(
        text_of(&rt, SUBAGENT_BAR_NAME_KEY),
        "Scout",
        "returning to a visited subagent restores its cached bar name on frame 0"
    );

    // 4. Switching to the top-level session shows the composer immediately (not the subagent bar).
    rt.update({
        let top_ref = f.top_ref.clone();
        move |w, _| w.open_tree_entry(top_ref)
    });
    rt.frame(0.0);
    assert!(
        find(&rt, "composer").is_some(),
        "switching to a top-level session shows the composer immediately"
    );
    assert!(find(&rt, SUBAGENT_BAR_KEY).is_none());
}
