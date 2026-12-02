//! Headless tests for opening a Subagent's Session, the band trail, the Subagent bar, stopping a working Subagent
//! from the Aside, bar, and Subagent Picker, Subagent Interventions, Sidekick `"Sessions"` trees and Subsessions, and
//! Aside unified-list keyboard navigation (issue #879).

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::SubagentTreeEvent;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    ActivityStatus, ApprovalSubject, Outlook, SessionReference, SessionSnapshot, SessionStanding,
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
use crate::transcript::{WORKING_INDICATOR_SUBAGENTS, subagent_intervention_key};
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
    let top_ref = SessionReference::new(Outlook::Local, top.id);
    let scout_ref = SessionReference::new(Outlook::Local, scout.id);
    let tracer_ref = SessionReference::new(Outlook::Local, tracer.id);
    let verifier_ref = SessionReference::new(Outlook::Local, verifier.id);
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
            false,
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
        sessions: Vec::new(),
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
        fixtures::listing(w, listed);
    });
    rt.frame(0.0);
    let open_ref = SessionReference::new(Outlook::Local, open_snapshot.session.id);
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
        &sessions::key_of(&SessionReference::new(Outlook::Local, other.id)),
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
            &sessions::key_of(&SessionReference::new(Outlook::Local, other.id)),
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
    let copilot_ref = SessionReference::new(Outlook::Local, copilot_sub.id);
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

    // 1. Stop from Aside entry button: immediate InterruptSession, never asks first.
    press(&mut rt, &aside::stop_key(&f.scout_ref));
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
    assert!(find(&rt, &aside::stop_key(&f.scout_ref)).is_none());
    assert!(find(&rt, &aside::stop_key(&f.tracer_ref)).is_none());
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

#[test]
fn sidekick_tree_sessions_subsession_acted_on_and_picker() {
    let now = SessionTimestamp(crate::testing::NOW);
    let sidekick = fixtures::session();
    let subagent = fixtures::subagent_session(sidekick.id, "claude", Some("claude-sonnet-4-6"));
    let local_subsession = fixtures::subsession(sidekick.id, "Sidekick");
    let remote_subsession = fixtures::session();
    let acted_on = fixtures::session();
    let unanswered_session = fixtures::session();

    let sidekick_ref = SessionReference::new(Outlook::Local, sidekick.id);
    let subagent_ref = SessionReference::new(Outlook::Local, subagent.id);
    let local_subsession_ref = SessionReference::new(Outlook::Local, local_subsession.id);
    let remote_subsession_ref =
        SessionReference::new(Outlook::Remote("studio".to_owned()), remote_subsession.id);
    let acted_on_ref = SessionReference::new(Outlook::Local, acted_on.id);
    let unanswered_ref =
        SessionReference::new(Outlook::Remote("laptop".to_owned()), unanswered_session.id);

    let mut unanswered_entry = fixtures::tree_session(
        unanswered_session.id,
        Some("laptop"),
        "Build macOS bundle",
        true,
        None,
        false,
    );
    unanswered_entry.unanswered = true;

    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &sidekick,
            "Sidekick",
            true,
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
        sessions: vec![
            fixtures::tree_session(
                local_subsession.id,
                None,
                "Refactor client tree",
                true,
                Some(ActivityStatus::Active),
                false,
            ),
            fixtures::tree_session(
                remote_subsession.id,
                Some("studio"),
                "Fix Windows focus",
                true,
                Some(ActivityStatus::Active),
                true,
            ),
            fixtures::tree_session(
                acted_on.id,
                None,
                "Triage flaky test",
                false,
                Some(ActivityStatus::Completed),
                false,
            ),
            unanswered_entry,
        ],
    };

    let listed = vec![
        fixtures::standing(
            fixtures::listed_at(&sidekick, "Sidekick", now),
            SessionStanding::Working,
            now,
        ),
        fixtures::standing(
            fixtures::listed_at(&local_subsession, "Refactor client tree", now),
            SessionStanding::Working,
            now,
        ),
        fixtures::listed_at(&acted_on, "Triage flaky test", now),
    ];

    let mut sidekick_snap = fixtures::snapshot(&sidekick, "Sidekick");
    sidekick_snap.session.working_since = Some(SessionTimestamp(now.0.saturating_sub(15_000)));
    fixtures::still_working(&mut sidekick_snap);

    let (mut rt, mut replies) = attach_window(
        listed,
        sidekick_snap,
        Some((sidekick_ref.clone(), tree.clone())),
    );
    rt.update(|w, _| {
        fixtures::remotes(
            w,
            vec![
                fixtures::remote("studio", "aa", shaman_protocol::RemoteStatus::Available),
                fixtures::remote("laptop", "bb", shaman_protocol::RemoteStatus::Unavailable),
            ],
        );
    });
    rt.frame(0.0);

    // Sidekick tree's Section reads "Sessions".
    assert_eq!(text_of(&rt, "aside-subagents-header"), "Sessions");

    // Unanswered Remote Session says "not answering" and takes no press.
    let unanswered_text = text_of(&rt, &aside::entry_key(&unanswered_ref));
    assert!(
        unanswered_text.contains("not answering"),
        "unanswered entry: {unanswered_text:?}"
    );
    press(&mut rt, &aside::entry_key(&unanswered_ref));
    assert_eq!(
        rt.state.model.open().route(),
        Some(&sidekick_ref),
        "unanswered Remote entry takes no press"
    );

    // Subagent Picker in a Sidekick's Session lists working Subagents AND working Sidekick Sessions.
    press(&mut rt, WORKING_INDICATOR_SUBAGENTS);
    assert!(rt.state.model.subagent_picker().is_open());
    assert!(find(&rt, &picker_row_key(&subagent_ref)).is_some());
    assert!(find(&rt, &picker_row_key(&local_subsession_ref)).is_some());
    assert!(find(&rt, &picker_row_key(&remote_subsession_ref)).is_some());
    assert!(
        find(&rt, &picker_row_key(&acted_on_ref)).is_none(),
        "settled Session is not in picker"
    );
    assert!(
        find(&rt, &picker_row_key(&unanswered_ref)).is_none(),
        "unanswered Session is not in picker"
    );

    // Stopping a working Sidekick Session from the picker sends InterruptSession immediately.
    press(&mut rt, &picker_stop_key(&local_subsession_ref));
    assert_eq!(interrupts(&mut replies), vec![local_subsession_ref.clone()]);

    // Open the Subsession from the picker: opens with a composer, under a band saying "begun by Sidekick",
    // keeping Sidekick filled in the Sidebar and keeping the Sidekick's "Sessions" tree in the Aside.
    press(&mut rt, &picker_row_key(&local_subsession_ref));
    assert_eq!(
        attach_requests(&mut replies),
        vec![(local_subsession_ref.clone(), true)],
        "Subsession opens via ViewAndAttach"
    );
    let mut subsession_snap = fixtures::snapshot(&local_subsession, "Refactor client tree");
    fixtures::still_working(&mut subsession_snap);
    hand_attached(&mut rt, local_subsession_ref.clone(), subsession_snap);

    assert!(
        find(&rt, "composer").is_some(),
        "Subsession opens with a composer"
    );
    assert!(find(&rt, SUBAGENT_BAR_KEY).is_none());
    assert_eq!(text_of(&rt, "band-title"), "Refactor client tree");
    assert_eq!(text_of(&rt, "band-begun-by"), "begun by Sidekick");
    assert_eq!(text_of(&rt, "aside-subagents-header"), "Sessions");
    // Sidebar keeps Sidekick's row filled (and hides Subsession by default).
    assert!(find(&rt, &sessions::key_of(&local_subsession_ref)).is_none());
    assert_ne!(
        element(&rt, &sessions::key_of(&sidekick_ref)).fill,
        element(&rt, &sessions::key_of(&acted_on_ref)).fill,
    );

    // Clicking "begun by Sidekick" returns to Sidekick.
    press(&mut rt, "band-begun-by");
    assert_eq!(rt.state.model.open().route(), Some(&sidekick_ref));
    let mut sidekick_snap2 = fixtures::snapshot(&sidekick, "Sidekick");
    fixtures::still_working(&mut sidekick_snap2);
    hand_attached(&mut rt, sidekick_ref.clone(), sidekick_snap2);
    let _ = asked(&mut replies);

    // Opening a Session the Sidekick only acted on (`subsession: false`) opens AS ITSELF:
    // no "begun by …", fills its own Sidebar row, and asks for its own tree.
    press(&mut rt, &aside::entry_key(&acted_on_ref));
    let acted_on_snap = fixtures::snapshot(&acted_on, "Triage flaky test");
    hand_attached(&mut rt, acted_on_ref.clone(), acted_on_snap);

    assert!(find(&rt, "band-begun-by").is_none());
    assert!(find(&rt, "composer").is_some());
    assert_eq!(
        rt.state.model.subagent_tree_request(),
        Some(acted_on_ref.clone()),
        "acted-on Session asks for its own tree rather than staying in the Sidekick's"
    );
    assert_ne!(
        element(&rt, &sessions::key_of(&acted_on_ref)).fill,
        element(&rt, &sessions::key_of(&sidekick_ref)).fill,
        "acted-on Session fills its own Sidebar row"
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

#[test]
fn subagent_debug_scenes_draw_cleanly() {
    for scene in [
        "subagent-session",
        "subagent-intervention",
        "subagent-picker",
        "sidekick-subagent-picker",
        "sidekick-subsession",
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
fn sidekick_aside_keeps_needs_intervention_on_local_entry_when_remote_subsession_is_unreachable() {
    let now = SessionTimestamp(crate::testing::NOW);
    let sidekick = fixtures::session();
    let local_sub = fixtures::subagent_session(sidekick.id, "claude", Some("claude-sonnet-4-6"));
    let remote_subsession = fixtures::session();
    let studio = Outlook::Remote("studio".to_owned());

    let sidekick_ref = SessionReference::new(Outlook::Local, sidekick.id);
    let local_sub_ref = SessionReference::new(Outlook::Local, local_sub.id);
    let remote_subsession_ref = SessionReference::new(studio.clone(), remote_subsession.id);

    let mut local_entry = fixtures::tree_entry(
        local_sub.id,
        sidekick.id,
        0,
        "Scout",
        "Check local status",
        ActivityStatus::Active,
        Some("claude-sonnet-4-6"),
    );
    local_entry.needs_intervention = true;
    local_entry.waiting = Waiting {
        approvals: 0,
        questionnaires: 1,
    };

    let tree = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &sidekick,
            "Sidekick",
            true,
            Some("claude"),
            Some(ActivityStatus::Active),
        ),
        subagents: vec![local_entry],
        sessions: vec![fixtures::tree_session(
            remote_subsession.id,
            Some("studio"),
            "Remote task",
            true,
            Some(ActivityStatus::Active),
            true,
        )],
    };

    let listed = vec![fixtures::listed_at(&sidekick, "Sidekick", now)];
    let mut sidekick_snap = fixtures::snapshot(&sidekick, "Sidekick");
    fixtures::still_working(&mut sidekick_snap);

    let (mut rt, _replies) = attach_window(listed, sidekick_snap, Some((sidekick_ref, tree)));
    rt.update(|w, _| {
        fixtures::remotes(
            w,
            vec![fixtures::remote(
                "studio",
                "aa",
                shaman_protocol::RemoteStatus::Available,
            )],
        );
    });
    rt.frame(0.0);

    // Open the Remote Subsession on `studio`, then mark `studio` Unreachable.
    press(&mut rt, &aside::entry_key(&remote_subsession_ref));
    let remote_snap = fixtures::snapshot(&remote_subsession, "Remote task");
    hand_attached(&mut rt, remote_subsession_ref.clone(), remote_snap);
    rt.update(|w, _| {
        fixtures::mark_unreachable(w, studio.clone());
    });
    rt.frame(0.0);

    // The Remote Subsession's own Intervention notice is held, while the reachable Local Subagent still shows it.
    assert!(
        find(&rt, &aside::intervention_key(&remote_subsession_ref)).is_none(),
        "unreachable Remote entry withholds what waits in it"
    );
    assert_eq!(
        text_of(&rt, &aside::intervention_key(&local_sub_ref)),
        "Needs an answer",
        "reachable Local entry still says what waits in it when Remote Subsession is unreachable"
    );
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
fn removing_remote_outlook_while_aside_focused_clears_aside_focus_on_local_landing() {
    let now = SessionTimestamp(crate::testing::NOW);
    let studio = Outlook::Remote("studio".to_owned());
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
        w.turn_outlook(studio.clone());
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
                    false,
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
                sessions: Vec::new(),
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

    assert_eq!(*rt.state.model.outlook(), Outlook::Local);
    assert!(rt.state.model.open().route().is_none());
    assert!(
        !rt.state.aside_focused,
        "removing the active Remote Outlook clears aside_focused on Local Landing"
    );
    assert!(
        rt.state.composer.focused,
        "composer gains focus on Local Landing after Remote Outlook removal"
    );
}
