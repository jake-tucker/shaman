//! A Transcript read as chosen, fed what its run would hand it: a settled Turn behind its fold and the fold opening in
//! place, a Turn still working with its work unfolded, a Group opening onto its members, the Transcript Settings both
//! Clients read, a Session on its way open and one that fails to, and what a secondary press and a link do. Each unit
//! is found by its key, open and shut, and read by what it says to a screen reader.

use rune::Runtime;
use shaman_client_model::transcript::UnitKey;
use shaman_protocol::{
    ActivityId, EffectiveSettings, FoldPosture, GroupPosture, ReasoningVisibility, SessionSnapshot,
    ToolCallVisibility, TurnId,
};

use super::*;
use crate::os::Recorded;
use crate::testing::{Opening, land, rect, settings_as};

/// A window whose run has listed `snapshot`'s Session under Settings as `edit` leaves their defaults, and opened it
/// as the reader pressing its row does, with what it asks of its run and of the OS.
fn reading_under(
    snapshot: &SessionSnapshot,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Replies, Recorded) {
    let opened = Opening::new().open();
    let (mut rt, recorded) = (opened.rt, opened.recorded);
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(edit));
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("the window asks for this machine's Sessions as its run begins");
    hand(
        &mut rt,
        RuntimeEvent::SessionsListed {
            request,
            sessions: vec![fixtures::listed(&snapshot.session, &snapshot.title)],
        },
    );
    press(&mut rt, &listed_key(&snapshot.session));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: SessionReference::new(Default::default(), snapshot.session.id),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    asked(&mut replies);
    (rt, replies, recorded)
}

/// A window reading `snapshot` under the default Settings.
fn read(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies, Recorded) {
    reading_under(snapshot, |_| ())
}

/// A Session titled "Folded" whose one Turn worked for 48 seconds and settled.
fn worked() -> (SessionSnapshot, TurnId, [ActivityId; 3]) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Folded");
    let (turn, work) = fixtures::worked(&mut snapshot);
    (snapshot, turn, work)
}

fn fold_key(turn: TurnId) -> String {
    UnitKey::TurnFold(turn).to_string()
}

fn group_key(first: ActivityId) -> String {
    UnitKey::Group(first).to_string()
}

fn activity_key(activity: ActivityId) -> String {
    UnitKey::Activity(activity).to_string()
}

/// The height the row keyed `key` stands at as drawn now, and the one it is moving to.
fn heights(rt: &Runtime<Window>, key: &str) -> (f32, f32) {
    let drawn = element(rt, key);
    (drawn.rect[3], drawn.target[3])
}

/// Whether anything keyed `key` is drawn, and not on its way out.
fn drawn(rt: &Runtime<Window>, key: &str) -> bool {
    find(rt, key).is_some()
}

#[test]
fn a_settled_turns_work_stands_behind_its_fold_and_the_prompt_and_answer_outside_it() {
    let (snapshot, turn, [tool, ..]) = worked();
    let (rt, _replies, _) = read(&snapshot);
    let fold = fold_key(turn);

    let marker = element(&rt, &marker_key(&fold));
    assert_eq!(marker.role, "button");
    assert_eq!(
        marker.label.as_deref(),
        Some("Worked for 48 seconds, 1 tool, 1 command, 1 edit"),
        "what its marker says, in words"
    );
    assert_eq!(marker.expanded, Some(false), "and that it stands shut");
    let shown = text_of(&rt, &marker_key(&fold));
    assert!(
        shown.contains("Worked for 48s") && shown.contains("1 tool · 1 command · 1 edit"),
        "{shown:?}"
    );
    assert!(!drawn(&rt, &group_key(tool)), "its work is behind it");

    // The Prompt is a bubble at the right of the column, and the answer follows the fold.
    let prompt = rect(&rt, &message_key(snapshot.messages[0].id));
    let bubble = rect(&rt, &text_key(&message_key(snapshot.messages[0].id)));
    let column = rect(&rt, "rows");
    assert!(
        (bubble.right() + 12.0 - column.right()).abs() <= 1.0 && bubble.x > column.x + 100.0,
        "the bubble stands at the column's trailing edge: {bubble:?} in {column:?}"
    );
    let marker = rect(&rt, &marker_key(&fold));
    let answer = rect(&rt, &message_key(snapshot.messages[1].id));
    assert!(prompt.bottom() <= marker.y && marker.bottom() <= answer.y);
    assert_eq!(
        element(&rt, &text_key(&message_key(snapshot.messages[0].id)))
            .text
            .as_deref(),
        Some("Fold the Turn's work away")
    );
    let answer = text_of(&rt, &text_key(&message_key(snapshot.messages[1].id)));
    assert!(
        answer.contains("The work now stands behind its fold. Its spring glides."),
        "the answer is drawn as Markdown, its emphasis no asterisks: {answer:?}"
    );
}

#[test]
fn a_turn_fold_is_one_row_that_glides_open_and_shut_on_a_spring_of_its_own() {
    let (snapshot, turn, [tool, command, edit]) = worked();
    let (mut rt, mut replies, _) = read(&snapshot);
    let fold = fold_key(turn);
    let rows = |rt: &Runtime<Window>| rt.state.model.transcript_rows().unwrap().len();
    let rows_shut = rows(&rt);
    let (shut, _) = heights(&rt, &fold);

    press(&mut rt, &marker_key(&fold));
    assert_eq!(rows(&rt), rows_shut, "opened, it is still one row");
    assert_eq!(element(&rt, &marker_key(&fold)).expanded, Some(true));
    assert!(
        asked(&mut replies).is_empty(),
        "opening a fold asks nothing of the run"
    );
    // Its work stands in it: one Group of the three, as the TUI groups them.
    let group = element(&rt, &marker_key(&group_key(tool)));
    assert_eq!(group.role, "button");
    assert_eq!(group.label.as_deref(), Some("1 tool, 1 command, 1 edit"));
    assert_eq!(group.expanded, Some(false));
    let (_, open) = heights(&rt, &fold);
    assert!(open > shut + 20.0, "{shut} then {open}");

    // It glides: partway at a twentieth of a second, there by its spring's 0.16 seconds and still after.
    rt.frame(0.05);
    let (partway, _) = heights(&rt, &fold);
    assert!(
        shut < partway && partway < open,
        "{shut} < {partway} < {open}"
    );
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    let (there, _) = heights(&rt, &fold);
    assert!((there - open).abs() <= 1.0, "{there} at 0.18s, not {open}");
    rt.frame(0.25);
    assert_eq!(heights(&rt, &fold).0, there, "and rests");

    // Its Group opens in place onto its members, each found by its key and saying what it is.
    press(&mut rt, &marker_key(&group_key(tool)));
    assert_eq!(
        element(&rt, &marker_key(&group_key(tool))).expanded,
        Some(true)
    );
    for (member, said) in [
        (tool, "Tool call, read_file src/transcript.rs, completed"),
        (command, "Command, cargo test, completed"),
    ] {
        let line = find(&rt, &activity_key(member))
            .and_then(|_| {
                rt.elements()
                    .into_iter()
                    .find(|e| e.label.as_deref() == Some(said) && !e.exiting)
            })
            .unwrap_or_else(|| panic!("{said:?} is drawn"));
        assert_eq!(line.expanded, Some(false), "{said}: its Fold stands shut");
    }
    assert!(drawn(&rt, &activity_key(edit)));
    assert_eq!(rows(&rt), rows_shut, "all of it in the fold's one row");

    // Shut again, it glides back to its marker.
    press(&mut rt, &marker_key(&fold));
    assert_eq!(element(&rt, &marker_key(&fold)).expanded, Some(false));
    rt.frame(0.05);
    let (closing, target) = heights(&rt, &fold);
    assert!(closing > target, "{closing} on its way to {target}");
    rt.frame(0.25);
    assert!((heights(&rt, &fold).0 - shut).abs() <= 1.0);
    assert!(!drawn(&rt, &group_key(tool)));
}

#[test]
fn a_turn_still_working_shows_its_work_unfolded_and_its_group_opens_in_place() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Working");
    fixtures::worked(&mut snapshot);
    let (working, [built, testing]) = fixtures::still_working(&mut snapshot);
    let (mut rt, _replies, _) = read(&snapshot);

    assert!(
        !drawn(&rt, &fold_key(working)),
        "a Turn still working has no fold"
    );
    let marker = element(&rt, &marker_key(&group_key(built)));
    assert_eq!(
        marker.label.as_deref(),
        Some("2 commands, running cargo test"),
        "its Spinner said in words, with the member it names"
    );
    assert_eq!(marker.expanded, Some(false));
    assert!(!drawn(&rt, &activity_key(testing)));

    press(&mut rt, &marker_key(&group_key(built)));
    assert_eq!(
        element(&rt, &marker_key(&group_key(built))).expanded,
        Some(true)
    );
    assert!(drawn(&rt, &activity_key(built)) && drawn(&rt, &activity_key(testing)));
    assert_eq!(
        text_of(&rt, &text_key(&activity_key(testing))),
        "cargo test"
    );
    settle(&mut rt);
    press(&mut rt, &marker_key(&group_key(built)));
    settle(&mut rt);
    assert_eq!(
        element(&rt, &marker_key(&group_key(built))).expanded,
        Some(false)
    );
    assert!(!drawn(&rt, &activity_key(testing)));
}

#[test]
fn the_transcript_reads_the_settings_both_clients_share() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Settings");
    let (worked, [tool, command, edit]) = fixtures::worked(&mut snapshot);
    let (working, [built, _]) = fixtures::still_working(&mut snapshot);
    let thinking = fixtures::act(
        &mut snapshot,
        shaman_protocol::Activity::Reasoning {
            id: ActivityId::new(),
            turn_id: working,
            status: shaman_protocol::ActivityStatus::Completed,
            title: Some("Which test".to_owned()),
            content: "The fold's test first.".to_owned(),
            content_truncated: false,
            duration_ms: Some(2_000),
        },
    );

    // As Shaman ships: Groups collapsed, Reasoning hidden, Tool Calls shown, Folds folded.
    let (rt, _, _) = read(&snapshot);
    assert!(drawn(&rt, &group_key(built)));
    assert!(!drawn(&rt, &group_key(thinking)), "Reasoning is hidden");
    assert_eq!(
        element(&rt, &marker_key(&fold_key(worked)))
            .label
            .as_deref(),
        Some("Worked for 48 seconds, 1 tool, 1 command, 1 edit")
    );

    // Groups off: each Activity a row of its own, its Fold as the fold posture opens it.
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.groups = GroupPosture::Off;
    });
    assert!(!drawn(&rt, &group_key(built)));
    assert!(drawn(&rt, &activity_key(built)));
    assert_eq!(
        element(&rt, &activity_key(built)).key,
        Some(activity_key(built))
    );

    // Groups expanded, the fold posture expanded: Groups open onto members whose Folds stand open.
    let (mut rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.groups = GroupPosture::Expanded;
        settings.transcript.default_fold_posture = FoldPosture::Expanded;
    });
    assert_eq!(
        element(&rt, &marker_key(&group_key(built))).expanded,
        Some(true)
    );
    press(&mut rt, &marker_key(&fold_key(worked)));
    settle(&mut rt);
    for member in [tool, command, edit] {
        let elements = rt.elements();
        let row = elements
            .iter()
            .find(|e| {
                !e.exiting
                    && e.expanded.is_some()
                    && e.role == "group"
                    && e.parent.is_some_and(|parent| {
                        elements[parent].key.as_deref() == Some(activity_key(member).as_str())
                    })
            })
            .unwrap_or_else(|| panic!("{member:?}'s line is drawn"));
        assert_eq!(row.expanded, Some(true), "{:?}", row.label);
    }

    // Reasoning shown, Tool Calls hidden: the Reasoning Group stands, no Tool Call is drawn or counted.
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
        settings.transcript.tool_call_visibility = ToolCallVisibility::Hidden;
    });
    let reasoning = element(&rt, &marker_key(&group_key(thinking)));
    assert_eq!(
        reasoning.label.as_deref(),
        Some("Thought: Which test, 2 seconds")
    );
    assert_eq!(
        element(&rt, &marker_key(&fold_key(worked)))
            .label
            .as_deref(),
        Some("Worked for 48 seconds, 1 command, 1 edit")
    );
}

#[test]
fn the_column_keeps_the_prototypes_cap_whatever_session_content_width_says() {
    let (snapshot, _, _) = worked();
    for width in [
        shaman_protocol::SessionContentWidth::Maximum(40),
        shaman_protocol::SessionContentWidth::Fill,
    ] {
        let (mut rt, _, _) = reading_under(&snapshot, |settings| {
            settings.session.content_width = width;
        });
        rt.set_viewport((1_800.0, 900.0), 2.0);
        settle(&mut rt);
        let column = rect(&rt, "rows");
        let composer = rect(&rt, "composer");
        assert_eq!(column.w, COLUMN, "{width:?}");
        assert_eq!(composer.w, COLUMN, "{width:?}");
        let main = rect(&rt, "session");
        assert!(
            (column.x - main.x - (main.w - COLUMN) / 2.0).abs() <= 1.0,
            "centred in the main view: {column:?} in {main:?}"
        );
    }
}

/// The Session `snapshot` listed, and the reader carried into it by pressing its row, its attach not yet answered.
fn on_its_way(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies) {
    let (mut rt, mut replies) = listing(&[(snapshot.session.clone(), "Draw the invite")]);
    press(&mut rt, &listed_key(&snapshot.session));
    assert!(
        asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ViewAndAttach(_)))),
        "its attach is asked for"
    );
    (rt, replies)
}

#[test]
fn a_session_on_its_way_is_named_at_once_blank_for_300ms_then_loading() {
    let (snapshot, _, _) = worked();
    let (mut rt, _replies) = on_its_way(&snapshot);

    assert_eq!(
        text_of(&rt, "band-title"),
        "Draw the invite",
        "the band takes the Title from the listing at once"
    );
    assert!(!drawn(&rt, "opening-loading"), "the main view is blank");
    assert!(!drawn(&rt, "composer"));
    rt.frame(0.25);
    assert!(!drawn(&rt, "opening-loading"), "still, at 250ms");
    rt.frame(0.06);
    assert_eq!(
        text_of(&rt, "opening-loading"),
        LOADING,
        "past 300ms it says so"
    );
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: SessionReference::new(Default::default(), snapshot.session.id),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    assert!(!drawn(&rt, "opening-loading"));
    assert_eq!(
        text_of(&rt, "band-title"),
        "Folded",
        "its own Title, once read"
    );
    assert!(rt.state.on_its_way.is_none());
}

#[test]
fn a_session_that_fails_to_open_is_an_error_row_with_try_again() {
    let (snapshot, _, _) = worked();
    let (mut rt, mut replies) = on_its_way(&snapshot);
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    rt.frame(0.4);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference: reference.clone(),
            failure: shaman_client_model::session::AttachFailure::other(
                "The session could not be read",
            ),
        },
    );

    assert!(!drawn(&rt, "opening-loading"));
    assert_eq!(
        text_of(&rt, "opening-error"),
        "Could not load session: The session could not be read",
        "in the model's words"
    );
    let retry = element(&rt, "opening-retry");
    assert_eq!(retry.role, "button");
    assert_eq!(retry.label.as_deref(), Some(TRY_AGAIN));
    assert_eq!(text_of(&rt, "band-title"), "Draw the invite", "still named");

    press(&mut rt, "opening-retry");
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(asked)) if *asked == reference
        )),
        "Try again asks for its attach again"
    );
    assert!(!drawn(&rt, "opening-error"));
    assert!(
        !drawn(&rt, "opening-loading"),
        "blank again for its quiet time"
    );
    rt.frame(0.31);
    assert!(drawn(&rt, "opening-loading"));
}

/// Drags from the start of the text keyed `from` to the end of the one keyed `to`.
fn drag_across(rt: &mut Runtime<Window>, from: &str, to: &str) {
    let from = rect(rt, from);
    let to = rect(rt, to);
    rt.pointer_down(from.x + 1.0, from.y + 4.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(to.right() - 1.0, to.bottom() - 4.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(to.right() - 1.0, to.bottom() - 4.0);
    rt.frame(0.0);
}

/// A secondary press at the middle of what is keyed `key`.
fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt.find(key).expect("something to press");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

/// The titles of the menu open, in order.
fn menu(rt: &Runtime<Window>) -> Vec<String> {
    rt.popup_menu()
        .map(|menu| {
            menu.entries()
                .iter()
                .filter_map(|entry| match entry {
                    rune::PopupEntry::Item(item) => Some(item.title().to_owned()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn one_drag_selects_across_messages_and_a_secondary_press_offers_copy_alone() {
    let (snapshot, _, _) = worked();
    let (mut rt, _, recorded) = read(&snapshot);
    let prompt = text_key(&message_key(snapshot.messages[0].id));
    let answer = text_key(&message_key(snapshot.messages[1].id));

    // With nothing selected a secondary press opens nothing: there is nothing to copy.
    secondary_press(&mut rt, &prompt);
    assert!(rt.popup_menu().is_none(), "{:?}", menu(&rt));

    drag_across(&mut rt, &prompt, &answer);
    let selected = rt.selected_text().expect("the drag selected");
    assert!(
        selected.contains("Fold the Turn's work away") && selected.contains("behind its fold"),
        "from the Prompt across to the answer: {selected:?}"
    );
    secondary_press(&mut rt, &prompt);
    assert_eq!(menu(&rt), ["Copy"], "Copy, and nothing else");
    rt.resolve_popup(Some(COPY.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(recorded.copied.borrow().as_slice(), [selected]);
}

#[test]
fn a_link_opens_in_the_systems_browser_and_a_secondary_press_on_it_offers_copy_link() {
    let (snapshot, _, _) = worked();
    let (mut rt, _, recorded) = read(&snapshot);
    let answer = text_key(&message_key(snapshot.messages[1].id));
    let link = link_at(&rt, &answer, "Rune");

    rt.pointer_down(link.0, link.1);
    rt.pointer_up(link.0, link.1);
    rt.frame(0.0);
    assert_eq!(
        recorded.opened.borrow().as_slice(),
        ["https://example.com/rune"]
    );
    assert!(
        rt.take_url_requests().is_empty(),
        "through the app's own service"
    );

    rt.secondary_down(link.0, link.1);
    rt.secondary_up(link.0, link.1);
    rt.frame(0.0);
    assert_eq!(menu(&rt), ["Copy link"], "Copy link, and nothing else");
    rt.resolve_popup(Some(COPY_LINK.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(
        recorded.copied.borrow().as_slice(),
        ["https://example.com/rune"]
    );
}

/// A point on the link that is the whole of a paragraph saying `link`, within what is keyed `within`: over its first
/// character.
fn link_at(rt: &Runtime<Window>, within: &str, link: &str) -> (f32, f32) {
    let elements = rt.elements();
    let paragraph = elements
        .iter()
        .filter(|e| !e.exiting && e.text.as_deref() == Some(link))
        .find(|e| {
            let mut at = e.parent;
            while let Some(parent) = at {
                if elements[parent].key.as_deref() == Some(within) {
                    return true;
                }
                at = elements[parent].parent;
            }
            false
        })
        .unwrap_or_else(|| panic!("a paragraph saying {link:?} within {within:?}"));
    let [x, y, _, h] = paragraph.rect;
    (x + 4.0, y + h / 2.0)
}
