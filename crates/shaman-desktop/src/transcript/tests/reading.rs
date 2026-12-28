//! A Transcript read as chosen, fed what its run would hand it: a settled Turn behind its fold and the fold opening in
//! place, a Turn still working with its work unfolded, a Group opening onto its members, the Transcript Settings both
//! Clients read, a Session on its way open and one that fails to, and what a secondary press and a link do. Each unit
//! is found by its key, open and shut, and read by what it says to a screen reader.

use std::time::{Duration, Instant};

use rune::Runtime;
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::transcript::{FoldStep, RowKey, UnitKey};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, FoldPosture, GroupPosture, MessageRole, MessageStatus,
    ReasoningVisibility, SessionDeleted, SessionSnapshot, ToolCallVisibility, TurnId, TurnStatus,
};

use super::*;
use crate::testing::{rect, server, within};

/// A Session titled "Folded" whose one Turn worked for 48 seconds and settled.
pub(super) fn worked() -> (SessionSnapshot, TurnId, [ActivityId; 3]) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Folded");
    let (turn, work) = fixtures::worked(&mut snapshot);
    (snapshot, turn, work)
}

/// A window reading `snapshot` under the default Settings, with what it asks of the OS.
pub(super) fn read(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies, Recorded) {
    reading_under(snapshot, |_| ())
}

pub(super) fn fold_key(turn: TurnId) -> String {
    UnitKey::TurnFold(turn).to_string()
}

pub(super) fn group_key(first: ActivityId) -> String {
    UnitKey::Group(first).to_string()
}

pub(super) fn activity_key(activity: ActivityId) -> String {
    UnitKey::Activity(activity).to_string()
}

/// The height the row keyed `key` stands at as drawn now, and the one it is moving to.
fn heights(rt: &Runtime<Window>, key: &str) -> (f32, f32) {
    let drawn = element(rt, key);
    (drawn.rect[3], drawn.target[3])
}

/// Whether anything keyed `key` is drawn, and not on its way out.
pub(super) fn drawn(rt: &Runtime<Window>, key: &str) -> bool {
    find(rt, key).is_some()
}

/// What the line of the Activity keyed `key` names itself to a screen reader, as the button it opens by, and whether
/// it says it stands open.
pub(super) fn line_name(rt: &Runtime<Window>, key: &str) -> (String, Option<bool>) {
    let line = element(rt, &line_key(key));
    assert_eq!(line.role, "button", "{key:?} opens by its line");
    (line.label.expect("a line names itself"), line.expanded)
}

/// The keys of the rows the model keeps, in reading order, and their version.
pub(super) fn row_keys(
    rt: &Runtime<Window>,
) -> (Vec<RowKey>, shaman_client_model::transcript::KeysVersion) {
    let rows = rt.state.model.transcript_rows().expect("a Session is open");
    (
        rows.rows().iter().map(|row| row.key).collect(),
        rows.keys_version(),
    )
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
    assert_eq!(
        text_of(&rt, &text_key(&marker_key(&fold))),
        "Worked for 48s"
    );
    assert_eq!(
        text_of(&rt, &format!("{}-counts", marker_key(&fold))),
        "1 tool · 1 command · 1 edit"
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
        text_of(&rt, &text_key(&message_key(snapshot.messages[0].id))),
        "Fold the Turn's work away"
    );
    assert_eq!(
        group_name(&rt, &message_key(snapshot.messages[0].id)),
        ("You".to_owned(), None),
        "the bubble says whose it is"
    );
    let said = text_of(&rt, &text_key(&message_key(snapshot.messages[1].id)));
    assert!(
        said.contains("The work now stands behind its fold. Its spring glides."),
        "the answer is drawn as Markdown, its emphasis no asterisks: {said:?}"
    );
}

#[test]
fn a_turn_fold_is_one_row_that_glides_open_and_shut_on_a_spring_of_its_own() {
    let (snapshot, turn, [tool, command, edit]) = worked();
    let (mut rt, mut replies, _) = read(&snapshot);
    let fold = fold_key(turn);
    let answer = message_key(snapshot.messages[1].id);
    let shut_rows = row_keys(&rt);
    let (shut, _) = heights(&rt, &fold);

    press(&mut rt, &marker_key(&fold));
    assert_eq!(
        row_keys(&rt),
        shut_rows,
        "opened, it is still one row, and no key has moved"
    );
    assert!(
        !within(&rt, &fold)
            .iter()
            .any(|e| e.key.as_deref() == Some(answer.as_str())),
        "the answer stands outside the fold, its own row"
    );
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

    // It glides: partway at a twentieth of a second, within a point of there by its spring's 0.16 seconds, and at rest
    // there soon after.
    rt.frame(0.05);
    let (partway, _) = heights(&rt, &fold);
    assert!(
        shut < partway && partway < open,
        "{shut} < {partway} < {open}"
    );
    frames(&mut rt, 8);
    let (there, _) = heights(&rt, &fold);
    assert!((there - open).abs() <= 1.0, "{there} at 0.18s, not {open}");
    rt.frame(0.25);
    assert_eq!(heights(&rt, &fold).0, open, "and rests open");

    // Its Group opens in place onto its members, each found by its key and saying what it is, and shut: each opens in
    // place by its line.
    press(&mut rt, &marker_key(&group_key(tool)));
    assert_eq!(
        element(&rt, &marker_key(&group_key(tool))).expanded,
        Some(true)
    );
    // The edit's file is named from where the Session works, in its platform's spelling.
    let edited = shaman_client_model::transcript::transcript_path(
        &fixtures::workspace().join("src/transcript.rs"),
        &fixtures::workspace(),
    );
    for (member, said) in [
        (
            tool,
            "Tool call, read_file path=src/transcript.rs, completed".to_owned(),
        ),
        (command, "Command, cargo test, completed".to_owned()),
        (edit, format!("File change, {edited}, completed")),
    ] {
        assert_eq!(line_name(&rt, &activity_key(member)), (said, Some(false)));
    }
    assert_eq!(row_keys(&rt), shut_rows, "all of it in the fold's one row");

    // Shut again, it glides back to its marker, every key where it was.
    press(&mut rt, &marker_key(&fold));
    assert_eq!(element(&rt, &marker_key(&fold)).expanded, Some(false));
    rt.frame(0.05);
    let (closing, target) = heights(&rt, &fold);
    assert!(closing > target, "{closing} on its way to {target}");
    rt.frame(0.25);
    assert!((heights(&rt, &fold).0 - shut).abs() <= 1.0);
    assert!(!drawn(&rt, &group_key(tool)));
    assert_eq!(row_keys(&rt), shut_rows);
}

#[test]
fn work_after_a_steer_opens_below_the_steer_and_no_key_moves() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Steered");
    let mut settled = fixtures::turn(TurnStatus::Completed);
    settled.settled_at = Some(shaman_protocol::SessionTimestamp(9_000));
    fixtures::say(
        &mut snapshot,
        settled.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Build it",
    );
    let built = fixtures::act(
        &mut snapshot,
        fixtures::command(settled.id, "cargo build", ActivityStatus::Completed),
    );
    let steer = fixtures::say(
        &mut snapshot,
        settled.id,
        MessageRole::User,
        MessageStatus::Completed,
        "And test it",
    );
    let tested = fixtures::act(
        &mut snapshot,
        fixtures::command(settled.id, "cargo test", ActivityStatus::Completed),
    );
    fixtures::say(
        &mut snapshot,
        settled.id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Built and tested.",
    );
    let fold = fold_key(settled.id);
    snapshot.turns.push(settled);
    let (mut rt, _replies) = reading(&snapshot);
    let shut_rows = row_keys(&rt);
    let later = RowKey::FoldRun(UnitKey::Activity(tested)).to_string();
    assert!(
        element(&rt, &later).rect[3] < 0.5,
        "shut, the later run's row stands at no height"
    );

    press(&mut rt, &marker_key(&fold));
    settle(&mut rt);
    assert_eq!(row_keys(&rt), shut_rows, "opened, no key has moved");
    let before = rect(&rt, &group_key(built));
    let steered = rect(&rt, &message_key(steer));
    let after = rect(&rt, &group_key(tested));
    assert!(
        before.bottom() <= steered.y && steered.bottom() <= after.y,
        "the work before the steer, the steer, the work after it: {before:?}, {steered:?}, {after:?}"
    );
    assert!(
        within(&rt, &later)
            .iter()
            .any(|e| e.key.as_deref() == Some(group_key(tested).as_str())),
        "the work after the steer stands in its run's row"
    );

    press(&mut rt, &marker_key(&fold));
    settle(&mut rt);
    assert_eq!(row_keys(&rt), shut_rows, "shut again, no key has moved");
    assert!(element(&rt, &later).rect[3] < 0.5);
}

#[test]
fn a_stopped_turns_marker_and_an_activity_of_a_kind_unknown_here_say_what_they_carry() {
    let (mut snapshot, turn, _) = worked();
    snapshot
        .turns
        .iter_mut()
        .find(|settled| settled.id == turn)
        .unwrap()
        .status = TurnStatus::Interrupted;
    let unknown = fixtures::act(
        &mut snapshot,
        Activity::Unknown {
            id: ActivityId::new(),
            turn_id: None,
            kind: "screen_recording".to_owned(),
        },
    );
    let (rt, _) = reading(&snapshot);

    let marker = element(&rt, &marker_key(&fold_key(turn)));
    assert_eq!(
        marker.label.as_deref(),
        Some("Stopped after 48 seconds, 1 tool, 1 command, 1 edit"),
        "its warning cross said in words"
    );
    assert_eq!(
        group_name(&rt, &activity_key(unknown)),
        (
            "Not shown: screen recording, from a newer Shaman".to_owned(),
            None
        ),
        "named by the kind it was sent as"
    );
}

#[test]
fn a_working_turn_opens_its_group_in_place() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Working");
    fixtures::worked(&mut snapshot);
    let (working, [built, testing]) = fixtures::still_working(&mut snapshot);
    let (mut rt, _replies, _) = read(&snapshot);
    let progress = marker_key(&fold_key(working));
    assert!(
        !drawn(&rt, &group_key(built)),
        "the work starts behind its live marker"
    );
    let marker = element(&rt, &progress);
    assert_eq!(
        marker.label.as_deref(),
        Some("Running cargo test, 2 commands"),
        "the action leads the live marker"
    );
    assert_eq!(marker.expanded, Some(false));
    assert!(!drawn(&rt, &activity_key(testing)));

    press(&mut rt, &progress);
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

/// A block of Reasoning of `turn_id`'s headed `title`, settled as `status` after `duration_ms`.
fn thought(turn_id: TurnId, title: &str, status: ActivityStatus, duration_ms: u64) -> Activity {
    Activity::Reasoning {
        id: ActivityId::new(),
        turn_id,
        status,
        title: Some(title.to_owned()),
        content: format!("Weighing up {title}."),
        content_truncated: false,
        duration_ms: Some(duration_ms),
    }
}

#[test]
fn reasoning_renders_inline_as_dimmed_prose_without_folding_or_grouping() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Thinking");
    let (working, _) = fixtures::still_working(&mut snapshot);
    let first = fixtures::act(
        &mut snapshot,
        thought(working, "Read the fold", ActivityStatus::Completed, 1_000),
    );
    let truncated = fixtures::act(
        &mut snapshot,
        Activity::Reasoning {
            id: ActivityId::new(),
            turn_id: working,
            status: ActivityStatus::Failed,
            title: Some("Try the spring".to_owned()),
            content: "Weighing up **Try the spring**.".to_owned(),
            content_truncated: true,
            duration_ms: Some(2_000),
        },
    );
    let live_empty = fixtures::act(
        &mut snapshot,
        Activity::Reasoning {
            id: ActivityId::new(),
            turn_id: working,
            status: ActivityStatus::Active,
            title: None,
            content: String::new(),
            content_truncated: false,
            duration_ms: None,
        },
    );
    let settled_truncated_only = fixtures::act(
        &mut snapshot,
        Activity::Reasoning {
            id: ActivityId::new(),
            turn_id: working,
            status: ActivityStatus::Completed,
            title: None,
            content: String::new(),
            content_truncated: true,
            duration_ms: None,
        },
    );
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
    });

    assert!(
        !drawn(&rt, &group_key(first)),
        "Reasoning blocks are never gathered into a Group"
    );
    let first_row = activity_key(first);
    assert!(drawn(&rt, &first_row));
    assert_eq!(text_of(&rt, &format!("{first_row}-title")), "Read the fold");
    assert_eq!(
        text_of(&rt, &text_key(&first_row)),
        "Weighing up Read the fold."
    );

    let truncated_row = activity_key(truncated);
    assert_eq!(
        text_of(&rt, &format!("{truncated_row}-title")),
        "Try the spring"
    );
    assert_eq!(
        text_of(&rt, &text_key(&truncated_row)),
        "Weighing up Try the spring."
    );
    assert_eq!(
        text_of(&rt, &format!("{truncated_row}-truncated")),
        "[Reasoning truncated]"
    );

    let live_row = activity_key(live_empty);
    assert_eq!(text_of(&rt, &text_key(&live_row)), "Thinking…");

    let settled_truncated_row = activity_key(settled_truncated_only);
    assert!(
        !drawn(&rt, &text_key(&settled_truncated_row)),
        "a settled empty truncated block does not show the Thinking placeholder"
    );
    assert_eq!(
        text_of(&rt, &format!("{settled_truncated_row}-truncated")),
        "[Reasoning truncated]"
    );
}

#[test]
fn the_transcript_reads_the_settings_both_clients_share() {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Settings");
    let (worked, _) = fixtures::worked(&mut snapshot);
    let (working, [built, _]) = fixtures::still_working(&mut snapshot);
    let thinking = fixtures::act(
        &mut snapshot,
        thought(working, "Which test", ActivityStatus::Completed, 2_000),
    );

    // With live work visible, Groups start collapsed.
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false
    });
    assert!(drawn(&rt, &group_key(built)));
    assert!(!drawn(&rt, &activity_key(thinking)), "Reasoning is hidden");
    assert_eq!(
        element(&rt, &marker_key(&fold_key(worked)))
            .label
            .as_deref(),
        Some("Worked for 48 seconds, 1 tool, 1 command, 1 edit")
    );

    // Groups off: each Activity a row of its own.
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.groups = GroupPosture::Off;
    });
    assert!(!drawn(&rt, &group_key(built)));
    assert!(
        row_keys(&rt)
            .0
            .contains(&RowKey::Unit(UnitKey::Activity(built))),
        "the command is a row of its own"
    );
    assert_eq!(
        line_name(&rt, &activity_key(built)),
        ("Command, cargo build, completed".to_owned(), Some(false)),
        "a lone Activity says what it is, and that it stands shut"
    );

    // Groups expanded: a Group stands open onto its members. The fold posture expanded: a member's Fold stands open,
    // as the model reads it for the window.
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.groups = GroupPosture::Expanded;
        settings.transcript.default_fold_posture = FoldPosture::Expanded;
    });
    assert_eq!(
        element(&rt, &marker_key(&group_key(built))).expanded,
        Some(true)
    );
    assert!(drawn(&rt, &activity_key(built)));
    let view = rt
        .state
        .model
        .view(rt.state.model.open().reference().unwrap())
        .unwrap();
    assert_eq!(view.fold_step(built, FoldStep::Folded), FoldStep::Expanded);

    // Reasoning shown, Tool Calls hidden: Reasoning renders inline, no Tool Call is drawn or counted.
    let (rt, _, _) = reading_under(&snapshot, |settings| {
        settings.transcript.compact_progress = false;
        settings.transcript.reasoning_visibility = ReasoningVisibility::Shown;
        settings.transcript.tool_call_visibility = ToolCallVisibility::Hidden;
    });
    assert_eq!(
        element(&rt, &activity_key(thinking)).label.as_deref(),
        Some("Thought: Which test")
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
        let composer = rect(&rt, "composer-box");
        assert_eq!(column.w, COLUMN, "{width:?}");
        assert_eq!(composer.w, COLUMN, "{width:?}");
        let main = rect(&rt, "session");
        assert!(
            (column.x - main.x - (main.w - COLUMN) / 2.0).abs() <= 1.0,
            "centred in the main view: {column:?} in {main:?}"
        );
    }
}

/// When the run is asked to wake the window to say a Session on its way is loading, as its latest reply wants.
fn wants_woken(replies: &mut Replies) -> Option<Instant> {
    std::iter::from_fn(|| replies.ready())
        .filter_map(|reply| reply.wants)
        .last()
        .and_then(|wants| wants.opening_loading)
}

#[test]
fn a_session_on_its_way_is_named_at_once_blank_for_its_quiet_time_then_loading() {
    let (first, _, _) = worked();
    let waiting = fixtures::session();
    let second = fixtures::snapshot(&fixtures::session(), "Second");
    let (mut rt, mut replies) = listing(&[
        (first.session.clone(), "Draw the invite"),
        (waiting.clone(), "Wait an hour"),
        (second.session.clone(), "Draw the band"),
    ]);
    asked(&mut replies);

    let before = Instant::now();
    press(&mut rt, &listed_key(&first.session));
    let after = Instant::now();
    assert_eq!(
        text_of(&rt, "band-title"),
        "Draw the invite",
        "the band takes the Title from the listing at once"
    );
    assert!(!drawn(&rt, "opening-loading"), "the main view is blank");
    let woken = wants_woken(&mut replies).expect("the run is asked to wake the window");
    assert!(
        woken >= before + Duration::from_millis(300) && woken <= after + Duration::from_millis(300),
        "300ms after it was opened"
    );

    // A wake ahead of its time says nothing: one whose quiet time lasts an hour, so no runner is slow enough to pass it.
    rt.update(|window, _| {
        window
            .model
            .set_opening_loading_delay(Duration::from_secs(3_600))
    });
    press(&mut rt, &listed_key(&waiting));
    hand(&mut rt, RuntimeEvent::OpeningLoadingDelayElapsed);
    assert!(!drawn(&rt, "opening-loading"));

    // Another, its quiet time set to pass at once, says it is loading as the run wakes the window.
    rt.update(|window, _| window.model.set_opening_loading_delay(Duration::ZERO));
    press(&mut rt, &listed_key(&second.session));
    assert_eq!(text_of(&rt, "band-title"), "Draw the band");
    assert!(
        !drawn(&rt, "opening-loading"),
        "not before the run wakes it"
    );
    hand(&mut rt, RuntimeEvent::OpeningLoadingDelayElapsed);
    assert_eq!(text_of(&rt, "opening-loading"), LOADING);
    assert_eq!(wants_woken(&mut replies), None, "nothing more to wake for");

    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: SessionReference::new(Default::default(), second.session.id),
            snapshot: Box::new(second.clone()),
        },
    );
    assert!(!drawn(&rt, "opening-loading"));
    assert_eq!(
        text_of(&rt, "band-title"),
        "Second",
        "its own Title, once read"
    );
}

/// The Session `snapshot` listed, the reader carried into it and its attach failing.
fn failed_to_open(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies, SessionReference) {
    let (mut rt, mut replies) = listing(&[(snapshot.session.clone(), "Draw the invite")]);
    let reference = carried_into(&mut rt, &mut replies, &snapshot.session);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference: reference.clone(),
            failure: shaman_client_model::session::AttachFailure::other(
                "The session could not be read",
            ),
        },
    );
    asked(&mut replies);
    (rt, replies, reference)
}

#[test]
fn a_session_that_fails_to_open_is_an_error_row_with_try_again() {
    let (snapshot, _, _) = worked();
    let (mut rt, mut replies, reference) = failed_to_open(&snapshot);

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
    let attaches = asked(&mut replies)
        .into_iter()
        .filter(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ViewAndAttach(_))))
        .collect::<Vec<_>>();
    assert!(
        matches!(
            attaches.as_slice(),
            [Ask::Runtime(RuntimeRequest::ViewAndAttach(asked))] if *asked == reference
        ),
        "Try again asks for its attach again, once: {} asked",
        attaches.len()
    );
    assert!(!drawn(&rt, "opening-error"));
    assert!(
        !drawn(&rt, "opening-loading"),
        "blank again for its quiet time"
    );
}

#[test]
fn a_session_known_deleted_that_fails_to_open_offers_the_way_back_and_not_try_again() {
    let (snapshot, _, _) = worked();
    let (mut rt, _replies, _) = failed_to_open(&snapshot);
    land(
        &mut rt,
        server(ManagedEvent::SessionDeleted(SessionDeleted {
            session_id: snapshot.session.id,
        })),
    );

    assert!(!drawn(&rt, "opening-retry"), "asking again could only fail");
    let back = element(&rt, "opening-back");
    assert_eq!(back.role, "button");
    assert_eq!(back.label.as_deref(), Some(BACK_TO_SESSIONS));
    press(&mut rt, "opening-back");
    assert!(drawn(&rt, "landing"), "back to the list");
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

/// A secondary press at `(x, y)`.
fn secondary_press_at(rt: &mut Runtime<Window>, (x, y): (f32, f32)) {
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

/// A secondary press at the middle of what is keyed `key`.
fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let at = rt.find(key).expect("something to press");
    secondary_press_at(rt, at);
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

/// A point over the first character of the link that is the whole of a paragraph saying `link`, within what is keyed
/// `key`.
fn link_at(rt: &Runtime<Window>, key: &str, link: &str) -> (f32, f32) {
    let paragraph = within(rt, key)
        .into_iter()
        .find(|e| e.text.as_deref() == Some(link))
        .unwrap_or_else(|| panic!("a paragraph saying {link:?} within {key:?}"));
    let [x, y, _, h] = paragraph.rect;
    (x + 4.0, y + h / 2.0)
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

    // On a link while something is selected: both, and nothing else.
    drag_across(&mut rt, &prompt, &answer);
    let link = link_at(&rt, &answer, "Rune");
    secondary_press_at(&mut rt, link);
    assert_eq!(menu(&rt), ["Copy", "Copy link"]);
    rt.resolve_popup(None).unwrap();
}

#[test]
fn a_menu_drawn_in_the_window_is_answered_by_a_press_and_leaves_the_keys_with_the_composer() {
    let (snapshot, _, _) = worked();
    let (mut rt, _, recorded) = read(&snapshot);
    // As on Linux, which has no pop-up menus of its own.
    rt.set_in_window_popup_menus(true);
    let prompt = text_key(&message_key(snapshot.messages[0].id));
    let answer = text_key(&message_key(snapshot.messages[1].id));
    let copy = format!("{}-item-{}", crate::popup::POPUP_MENU_KEY, COPY.0);
    let in_composer = |rt: &Runtime<Window>| element(rt, "composer").focused;
    assert!(in_composer(&rt));

    drag_across(&mut rt, &prompt, &answer);
    let selected = rt.selected_text().expect("the drag selected");
    secondary_press(&mut rt, &prompt);
    assert!(drawn(&rt, &copy) && rt.state.popup_open());

    // Its keys are its own: no chord opens anything over it.
    let mut primary = rune::Mods::default();
    if rt.state.platform == crate::platform::Platform::Mac {
        primary.cmd = true;
    } else {
        primary.ctrl = true;
    }
    rt.key(rune::KeyEvent {
        key: rune::Key::Command('k'),
        mods: primary,
    });
    rt.frame(0.0);
    assert!(!rt.state.model.command_palette().is_open());

    press(&mut rt, &copy);
    settle(&mut rt);
    assert_eq!(recorded.copied.borrow().as_slice(), [selected]);
    assert!(!drawn(&rt, &copy) && !rt.state.has_open_menu());
    assert!(in_composer(&rt), "as before the menu opened");

    // Escape shuts it, and so does a press beside it, with nothing copied.
    for by_escape in [true, false] {
        drag_across(&mut rt, &prompt, &answer);
        secondary_press(&mut rt, &prompt);
        assert!(drawn(&rt, &copy));
        if by_escape {
            rt.key(rune::Key::Escape.into());
        } else {
            rt.pointer_down(4.0, 4.0);
            rt.pointer_up(4.0, 4.0);
        }
        settle(&mut rt);
        assert!(!drawn(&rt, &copy) && !rt.state.has_open_menu());
        assert!(in_composer(&rt));
    }
    assert_eq!(recorded.copied.borrow().len(), 1);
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

    secondary_press_at(&mut rt, link);
    assert_eq!(menu(&rt), ["Copy link"], "Copy link, and nothing else");
    rt.resolve_popup(Some(COPY_LINK.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(
        recorded.copied.borrow().as_slice(),
        ["https://example.com/rune"]
    );
}

#[test]
fn prompt_references_open_the_issue_in_shaman_and_preserve_a_deep_link_for_open_and_copy() {
    use shaman_protocol::{ComposerReference, ReferenceBinding};
    let (mut snapshot, _, _) = worked();
    let prompt = &mut snapshot.messages[0];
    let key = text_key(&message_key(prompt.id));
    let issue = "https://github.com/other/tools/issues/123";
    let review = "https://github.com/acme/widgets/pull/142#discussion_r77";
    prompt.content = "See #123 and #142, also #123".to_owned();
    prompt.references = vec![
        ReferenceBinding {
            span: (4..8).into(),
            target: ComposerReference::of_page(issue).unwrap(),
        },
        ReferenceBinding {
            span: (13..17).into(),
            target: ComposerReference {
                title: Some("Fix the menu".to_owned()),
                state: Some("Merged".to_owned()),
                ..ComposerReference::of_page(review).unwrap()
            },
        },
    ];
    let (mut rt, _, recorded) = read(&snapshot);
    let point = rt
        .find(review)
        .expect("the prompt holds a link to the review");
    rt.pointer_move(point.0, point.1);
    rt.frame(0.0);
    rt.frame(1.0);
    let (tip, _) = rt
        .help_tooltip()
        .expect("hover describes the selected pull request");
    assert!(tip.contains("Fix the menu") && tip.contains("Merged"));
    secondary_press_at(&mut rt, point);
    assert_eq!(menu(&rt), ["Copy link"]);
    rt.resolve_popup(Some(COPY_LINK.0)).unwrap();
    rt.frame(0.0);
    assert_eq!(recorded.copied.borrow().as_slice(), [review]);
    press(&mut rt, review);
    assert_eq!(recorded.opened.borrow().as_slice(), [review]);
    drag_across(&mut rt, &key, &key);
    assert_eq!(
        rt.selected_text().unwrap(),
        format!("See {issue} and {review}, also #123")
    );
    press(&mut rt, issue);
    assert!(rt.state.issues_open());
    let selected = rt.state.model.issues().selected().unwrap();
    assert_eq!(selected.issue.scope, "other/tools");
    assert_eq!(selected.issue.key, "123");
    assert_eq!(recorded.opened.borrow().as_slice(), [review]);
}

#[test]
fn a_model_mention_after_an_issue_keeps_both_pills_and_copies_both_destinations() {
    use shaman_protocol::{ComposerReference, Origin, ReferenceBinding};
    let (mut snapshot, _, _) = worked();
    let prompt = &mut snapshot.messages[0];
    let key = text_key(&message_key(prompt.id));
    let issue = "https://github.com/other/tools/issues/123";
    prompt.content = "Check #123 with model:codex/gpt-5.4 please".into();
    prompt.references = vec![ReferenceBinding {
        span: (6..10).into(),
        target: ComposerReference::of_page(issue).unwrap(),
    }];
    let (mut rt, _, _) = read(&snapshot);
    rt.update(|w, _| {
        w.model
            .model_picker_mut()
            .adopt_catalog(Origin::Local, fixtures::sample_model_catalog());
    });
    rt.frame(0.0);
    // Rune exposes the source of each pill between direction isolates.
    assert_eq!(
        crate::testing::text_of(&rt, &key),
        format!("Check \u{2068}{issue}\u{2069} with \u{2068}model:codex/gpt-5.4\u{2069} please")
    );
    drag_across(&mut rt, &key, &key);
    assert_eq!(
        rt.selected_text().unwrap(),
        format!("Check {issue} with model:codex/gpt-5.4 please")
    );
}
