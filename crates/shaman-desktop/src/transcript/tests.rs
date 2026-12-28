//! The first window fed what its run would hand it, with no Server and no tokio: the Sessions listed, one opened, its
//! Transcript drawn as the model's rows and streamed into at the foot, and a Prompt sent, each read off what is drawn
//! by key and off what the window asked of its run.

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::SessionEvent;
use shaman_client_model::transcript::UnitKey;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    EffectiveSettings, MessageId, MessageRole, MessageStatus, Session, SessionChange,
    SessionReference, SessionRevision, SessionSnapshot, SessionUpdate, TurnStatus,
};

use super::*;
use crate::fixtures;
use crate::os::Recorded;
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, press, running, settings_as, text_of,
};

/// What a reader sees of a Session's row in the list, and of a Transcript's row, by key.
fn listed_key(session: &Session) -> String {
    crate::sessions::key_of(&SessionReference::new(Default::default(), session.id))
}

fn message_key(message: MessageId) -> String {
    UnitKey::Message(message).to_string()
}

fn said(rt: &Runtime<Window>, message: MessageId) -> String {
    text_of(rt, &text_key(&message_key(message)))
}

/// A window whose run has listed `sessions`, each titled as `titles` says, answering what it asks of its run from
/// here.
fn listing(sessions: &[(Session, &str)]) -> (Runtime<Window>, Replies) {
    let (rt, replies, _) = listing_under(sessions, |_| ());
    (rt, replies)
}

/// A window whose run has listed `sessions` under Settings as `edit` leaves their defaults, with what it asks of its
/// run and of the OS.
fn listing_under(
    sessions: &[(Session, &str)],
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Replies, Recorded) {
    let Opened {
        mut rt, recorded, ..
    } = opened();
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(edit));
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("the window asks for this machine's Sessions as its run begins");
    let now = shaman_protocol::SessionTimestamp::now();
    let sessions = sessions
        .iter()
        .map(|(session, title)| fixtures::listed_at(session, title, now))
        .collect();
    hand(&mut rt, RuntimeEvent::SessionsListed { request, sessions });
    (rt, replies, recorded)
}

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

/// What the first group drawn within the element keyed `key` names itself to a screen reader, and whether it says it
/// stands open: a Prompt's bubble, an Activity's line.
fn group_name(rt: &Runtime<Window>, key: &str) -> (String, Option<bool>) {
    let group = crate::testing::within(rt, key)
        .into_iter()
        .find(|e| e.role == "group" && e.label.is_some())
        .unwrap_or_else(|| panic!("{key:?} holds a named group"));
    (group.label.unwrap(), group.expanded)
}

/// The reader presses `session`'s row in the list, which asks its run for the Session's attach and nothing of it is
/// answered yet; answers where the window is carried.
fn carried_into(
    rt: &mut Runtime<Window>,
    replies: &mut Replies,
    session: &Session,
) -> SessionReference {
    press(rt, &listed_key(session));
    let reference = SessionReference::new(Default::default(), session.id);
    assert!(
        asked(replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(asked)) if *asked == reference
        )),
        "opening a Session asks for its attach"
    );
    reference
}

/// A window with `snapshot` open, as its run answered the reader's opening it from the list.
fn reading(snapshot: &SessionSnapshot) -> (Runtime<Window>, Replies) {
    let (rt, replies, _) = reading_under(snapshot, |_| ());
    (rt, replies)
}

/// A window with `snapshot` open under Settings as `edit` leaves their defaults, as its run answered the reader's
/// opening it from the list, with what it asks of its run and of the OS.
fn reading_under(
    snapshot: &SessionSnapshot,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Replies, Recorded) {
    let (mut rt, mut replies, recorded) =
        listing_under(&[(snapshot.session.clone(), &snapshot.title)], edit);
    let reference = carried_into(&mut rt, &mut replies, &snapshot.session);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot.clone()),
        },
    );
    settle(&mut rt);
    // What it answered so far is read; a test reads what follows.
    asked(&mut replies);
    (rt, replies, recorded)
}

/// Frames until every row has eased to its height and the scroll to where it is going.
fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(1.0);
    }
}

/// `count` frames, a sixtieth of a second each.
fn frames(rt: &mut Runtime<Window>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

/// `changes` streamed into the open Session `snapshot` as `revision`, as the run hands them over.
fn stream(
    rt: &mut Runtime<Window>,
    snapshot: &SessionSnapshot,
    revision: u64,
    changes: Vec<SessionChange>,
) {
    hand(
        rt,
        RuntimeEvent::Session(SessionEvent::Updated(SessionUpdate {
            session_id: snapshot.session.id,
            revision: SessionRevision(revision),
            changes,
        })),
    );
}

fn appended(message: MessageId, content: &str) -> SessionChange {
    SessionChange::MessageContentAppended {
        message_id: message,
        content: content.to_owned(),
    }
}

/// A Session titled `title` holding a conversation of `turns` settled Turns and one still streaming its answer, and
/// that answer's id.
fn conversation(title: &str, turns: usize) -> (SessionSnapshot, MessageId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, title);
    let answer = fixtures::conversation(&mut snapshot, turns);
    (snapshot, answer)
}

#[test]
fn a_reader_sees_this_machines_sessions_and_opens_one() {
    let first = fixtures::session();
    let second = fixtures::session();
    let (mut rt, _replies) = listing(&[(first.clone(), "Draw the invite"), (second.clone(), "")]);

    let row = element(&rt, &listed_key(&first));
    assert_eq!(row.role, "button");
    assert_eq!(row.label.as_deref(), Some("Draw the invite"));
    // A Session not titled yet is named by its id.
    assert_eq!(
        element(&rt, &listed_key(&second)).label,
        Some(second.id.to_string())
    );
    assert!(find(&rt, "landing").is_some(), "nothing is open yet");

    let (snapshot, answer) = {
        let mut snapshot = fixtures::snapshot(&first, "Draw the invite");
        let answer = fixtures::conversation(&mut snapshot, 1);
        (snapshot, answer)
    };
    press(&mut rt, &listed_key(&first));
    assert!(find(&rt, "landing").is_none(), "carried into it at once");
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: SessionReference::new(Default::default(), first.id),
            snapshot: Box::new(snapshot.clone()),
        },
    );
    assert_eq!(text_of(&rt, "band-title"), "Draw the invite");
    assert_eq!(
        said(&rt, answer),
        "The window draws the rows the model keeps"
    );
    assert_eq!(
        said(&rt, snapshot.messages[0].id),
        "Question 1: what does the module at step 1 do?"
    );
}

#[test]
fn a_transcript_is_the_models_rows_each_drawn_under_its_key_and_only_in_view() {
    let (snapshot, _) = conversation("Long", 200);
    let (rt, _replies) = reading(&snapshot);

    let rows = rt
        .state
        .model
        .transcript_rows()
        .expect("the Session is open")
        .rows()
        .iter()
        .map(|row| row.key.to_string())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), snapshot.transcript.len(), "one row a unit");
    let drawn = rt
        .elements()
        .into_iter()
        .filter(|element| !element.exiting)
        .filter_map(|element| element.key)
        .filter(|key| rows.contains(key))
        .collect::<Vec<_>>();
    assert!(!drawn.is_empty());
    assert!(
        drawn.len() < rows.len() / 2,
        "only the rows around the view are built: {} of {}",
        drawn.len(),
        rows.len()
    );
    // At the foot, where a Session opens.
    assert!(drawn.contains(rows.last().unwrap()), "{drawn:?}");
    assert!(!drawn.contains(&rows[0]));
}

#[test]
fn a_turn_streams_in_at_the_foot() {
    let (snapshot, answer) = conversation("Streaming", 30);
    let (mut rt, mut replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(
        Default::default(),
        snapshot.session.id,
    ));

    let words = " and grows as the Agent writes, line after line, until it is longer than the view is tall.";
    let mut revision = snapshot.revision.0;
    for _ in 0..40 {
        revision += 1;
        stream(&mut rt, &snapshot, revision, vec![appended(answer, words)]);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);

    assert!(said(&rt, answer).ends_with(words.repeat(40).as_str()));
    let view = element(&rt, &viewport).rect;
    let foot = element(&rt, &message_key(answer)).rect;
    assert!(
        (foot[1] + foot[3] - (view[1] + view[3])).abs() <= 1.0,
        "the foot follows the Message as it grows: the row ends at {} and the view at {}",
        foot[1] + foot[3],
        view[1] + view[3]
    );
    // Each event the run handed was answered, by its ticket.
    let answered = std::iter::from_fn(|| replies.ready())
        .filter(|reply| reply.answers.is_some())
        .count();
    assert_eq!(answered, 40);
}

#[test]
fn a_streaming_message_with_a_short_last_line_settles_without_clipping_or_fading_the_last_line() {
    let faded_in_row = |rt: &Runtime<Window>, row_key: &str| {
        let drawn = element(rt, row_key);
        let scale = rt.env.scale;
        let row_top = drawn.rect[1] * scale;
        let row_bottom = (drawn.rect[1] + drawn.rect[3]) * scale;
        rt.instances
            .iter()
            .filter(|inst| {
                inst.rect[1] >= row_top - 1.0
                    && inst.rect[1] + inst.rect[3] <= row_bottom + 1.0
                    && rune::render::unpack_fade(inst.fade).0[3].abs() > 0.01
            })
            .count()
    };

    let (mut snapshot, answer) = conversation("Working", 2);
    snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    let (mut rt, _replies) = reading(&snapshot);
    let row_key = message_key(answer);

    // Append enough prose to wrap onto a second line with a short tail, while the Message remains
    // `MessageStatus::Streaming` (as while a Turn is still working or waiting on background work).
    let tail = ", and now waiting for the TUI (`integration`) and `shaman-desktop` watch outcome tests to build and run.";
    let mut revision = snapshot.revision.0 + 1;
    stream(&mut rt, &snapshot, revision, vec![appended(answer, tail)]);
    rt.frame(1.0 / 60.0);

    // Right after growing, the row glides smoothly into its new height under the feather edge.
    let growing = element(&rt, &row_key);
    assert!(
        growing.rect[3] < growing.target[3],
        "newly wrapped streaming text eases open instead of snapping: rect={:?}, target={:?}",
        growing.rect,
        growing.target
    );
    assert!(
        faded_in_row(&rt, &row_key) > 0,
        "FAST_FEATHER still softens the growing edge while new lines enter"
    );

    // Once frames settle naturally (without `tx.settle()` or completing the Message), the entire
    // last line must stand at full height with no bottom fade clipping it.
    frames(&mut rt, 120);
    let settled = element(&rt, &row_key);
    assert!(
        (settled.rect[3] - settled.target[3]).abs() <= 0.5,
        "a paused streaming Message must not withhold part of its last line: rect={:?}, target={:?}",
        settled.rect,
        settled.target
    );
    assert_eq!(
        faded_in_row(&rt, &row_key),
        0,
        "no bottom fade should remain over a settled streaming Message"
    );

    // A second streaming Message added mid-turn (e.g. while waiting on background commands) with a
    // short final line also glides in and settles at full height above the Working Indicator.
    let follow_up = MessageId::new();
    revision += 1;
    stream(
        &mut rt,
        &snapshot,
        revision,
        vec![SessionChange::MessageAdded {
            message: shaman_protocol::Message {
                id: follow_up,
                turn_id: snapshot.turns.last().unwrap().id,
                role: MessageRole::Agent,
                status: MessageStatus::Streaming,
                content: "`shaman-client-model` tests passed. Now waiting for the TUI (`integration`) and `shaman-desktop` watch outcome tests to build and run.".to_owned(),
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                truncated: false,
                pictures: Vec::new(),
                author: None,
            },
        }],
    );
    rt.frame(1.0 / 60.0);
    let follow_key = message_key(follow_up);
    let follow_growing = element(&rt, &follow_key);
    assert!(
        follow_growing.rect[3] < follow_growing.target[3],
        "a newly added streaming Message eases open: rect={:?}, target={:?}",
        follow_growing.rect,
        follow_growing.target
    );
    frames(&mut rt, 120);
    let follow_settled = element(&rt, &follow_key);
    assert!(
        (follow_settled.rect[3] - follow_settled.target[3]).abs() <= 0.5,
        "a newly added paused streaming Message must not clip its last line: rect={:?}, target={:?}",
        follow_settled.rect,
        follow_settled.target
    );
    assert_eq!(
        faded_in_row(&rt, &follow_key),
        0,
        "no bottom fade should remain over a newly added settled streaming Message"
    );
    let indicator = element(&rt, WORKING_INDICATOR);
    assert!(
        indicator.rect[1] >= follow_settled.rect[1] + follow_settled.rect[3] - 0.5,
        "Working Indicator stays cleanly below the settled streaming Message: message={:?}, indicator={:?}",
        follow_settled.rect,
        indicator.rect
    );
}

#[test]
fn working_indicator_stays_at_the_foot_while_reading_earlier_messages() {
    let (mut snapshot, answer) = conversation("Reading earlier messages", 60);
    snapshot.session.status = shaman_protocol::SessionStatus::Active;
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    let (mut rt, _replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(Origin::Local, snapshot.session.id));
    let (x, y) = rt.find(&viewport).unwrap();
    let initial = element(&rt, WORKING_INDICATOR).rect;
    for frame in 0..100 {
        if frame < 60 {
            rt.wheel(x, y, 60.0);
        }
        rt.frame(1.0 / 60.0);
        let drawn = element(&rt, WORKING_INDICATOR).rect;
        assert!(
            (drawn[1] - initial[1]).abs() <= 0.5,
            "frame {frame}: {drawn:?} left {initial:?}"
        );
    }
    assert!(
        find(&rt, &message_key(answer)).is_none(),
        "even the last message has unmounted"
    );
}

#[test]
fn waiting_and_monitoring_keep_their_clock_beside_latest() {
    let since = Some(SessionTimestamp(crate::testing::NOW - 65_000));
    for (working, monitoring, label) in [
        (since, None, "Waiting for subagents"),
        (None, since, "Monitoring"),
    ] {
        let mut snapshot = fixtures::snapshot(&fixtures::session(), label);
        fixtures::settled_conversation(&mut snapshot, 20);
        snapshot.session.working_since = working;
        snapshot.session.monitoring_since = monitoring;
        let (mut rt, _) = reading(&snapshot);
        let (x, y) = rt.find(WORKING_INDICATOR).unwrap();
        rt.wheel(x, y, 300.0);
        frames(&mut rt, 30);
        assert!(find(&rt, LATEST).is_some());
        assert_eq!(text_of(&rt, "working-indicator-label"), label);
        let clock = element(&rt, "working-indicator-detail");
        assert!(!clock.text_cut);
        assert!((clock.rect[1] + clock.rect[3] / 2.0 - y).abs() < 1.0);
    }
}

#[test]
fn latest_shares_the_working_line_and_returns_to_following_without_taking_focus() {
    let (mut snapshot, answer) = conversation("Follow latest", 40);
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    let (mut rt, _replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(Origin::Local, snapshot.session.id));
    let (x, y) = rt.find(&viewport).unwrap();
    assert!(element(&rt, "composer").focused);
    assert!(find(&rt, LATEST).is_none());
    rt.wheel(x, y, 30.0);
    frames(&mut rt, 20);
    let latest = element(&rt, LATEST);
    assert_eq!(latest.role, "button");
    assert_eq!(latest.label.as_deref(), Some("Latest"));
    let line = element(&rt, WORKING_INDICATOR).rect;
    assert!((latest.rect[1] + latest.rect[3] / 2.0 - line[1] - line[3] / 2.0).abs() < 1.0);
    assert!(latest.rect[0] > line[0] + line[2] / 2.0);
    press(&mut rt, LATEST);
    frames(&mut rt, 45);
    assert!(element(&rt, "composer").focused);
    assert!(find(&rt, LATEST).is_none());
    stream(
        &mut rt,
        &snapshot,
        snapshot.revision.0 + 1,
        vec![appended(answer, &"\n\nMore output".repeat(10))],
    );
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
        assert!(find(&rt, LATEST).is_none());
    }
    assert_eq!(rt.scroll_at_bottom(&viewport), Some(true));
}

#[test]
fn latest_outlives_work_then_gives_the_whole_view_back_at_the_bottom() {
    let (mut snapshot, answer) = conversation("Finishing while reading", 30);
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    let (mut rt, _replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(Origin::Local, snapshot.session.id));
    // A wheel over either part of the pinned line still scrolls the transcript beneath it.
    let (x, y) = rt.find(WORKING_INDICATOR).unwrap();
    rt.wheel(x, y, 300.0);
    frames(&mut rt, 30);
    assert_eq!(rt.scroll_at_bottom(&viewport), Some(false));
    let before = element(&rt, LATEST).rect;
    stream(
        &mut rt,
        &snapshot,
        snapshot.revision.0 + 1,
        vec![
            SessionChange::TurnStatusChanged {
                turn_id: snapshot.turns.last().unwrap().id,
                status: TurnStatus::Completed,
                settled_at: Some(SessionTimestamp(2_000)),
            },
            SessionChange::SessionWorkingChanged {
                working_since: None,
            },
        ],
    );
    frames(&mut rt, 30);
    assert!(find(&rt, WORKING_INDICATOR).is_none());
    assert_eq!(element(&rt, LATEST).rect, before);
    let (x, y) = rt.find(LATEST).unwrap();
    rt.wheel(x, y, -300.0);
    frames(&mut rt, 45);
    assert!(find(&rt, LATEST).is_none());
    let bottom = |key: &str| crate::testing::rect(&rt, key).bottom();
    assert!((bottom(&message_key(answer)) - bottom(&viewport)).abs() < 1.0);
}

#[test]
fn working_indicator_stays_fixed_at_bottom_once_it_reaches_the_composer_while_streaming() {
    let (mut snapshot, answer) = conversation("Long streaming", 20);
    snapshot.session.status = shaman_protocol::SessionStatus::Active;
    snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    let (mut rt, _replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(
        Default::default(),
        snapshot.session.id,
    ));
    let view = element(&rt, &viewport).rect;
    let view_bottom = view[1] + view[3];
    let initial_indicator = element(&rt, WORKING_INDICATOR).rect;
    assert!(
        (initial_indicator[1] + initial_indicator[3] - view_bottom).abs() <= 0.5,
        "overflowing Transcript starts with Working Indicator flush at viewport bottom: indicator={initial_indicator:?}, view={view:?}"
    );

    // Stream text chunk-by-chunk across many wrapped lines and check EVERY frame.
    let mut revision = snapshot.revision.0;
    let chunk =
        " This sentence keeps adding words so the streaming Agent Message wraps onto another line.";
    for step in 0..8 {
        revision += 1;
        stream(&mut rt, &snapshot, revision, vec![appended(answer, chunk)]);
        for frame in 0..10 {
            rt.frame(1.0 / 60.0);
            let indicator = element(&rt, WORKING_INDICATOR).rect;
            let message = element(&rt, &message_key(answer)).rect;
            let indicator_bottom = indicator[1] + indicator[3];
            assert!(
                (indicator_bottom - view_bottom).abs() <= 0.5,
                "step {step} frame {frame}: Working Indicator bounced away from viewport bottom: \
                 indicator={indicator:?}, view_bottom={view_bottom}"
            );
            assert!(
                (message[1] + message[3] - indicator[1]).abs() <= 1.0,
                "step {step} frame {frame}: streaming Message detached from Working Indicator: \
                 message={message:?}, indicator={indicator:?}"
            );
        }
    }

    // Adding a second streaming Message mid-turn also keeps the Working Indicator pinned in place.
    let follow_up = MessageId::new();
    revision += 1;
    stream(
        &mut rt,
        &snapshot,
        revision,
        vec![SessionChange::MessageAdded {
            message: shaman_protocol::Message {
                id: follow_up,
                turn_id: snapshot.turns.last().unwrap().id,
                role: MessageRole::Agent,
                status: MessageStatus::Streaming,
                content: "A follow-up streaming paragraph that arrives mid-turn while the Session still works.".to_owned(),
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                truncated: false,
                pictures: Vec::new(),
                author: None,
            },
        }],
    );
    for frame in 0..30 {
        rt.frame(1.0 / 60.0);
        let indicator = element(&rt, WORKING_INDICATOR).rect;
        let indicator_bottom = indicator[1] + indicator[3];
        assert!(
            (indicator_bottom - view_bottom).abs() <= 0.5,
            "mid-turn follow-up frame {frame}: Working Indicator bounced away from viewport bottom: \
             indicator={indicator:?}, view_bottom={view_bottom}"
        );
    }

    // Completing the Turn alongside a final Message removes the Working Indicator cleanly without
    // leaving stale keys in the virtual list.
    let closing = MessageId::new();
    revision += 1;
    let turn_id = snapshot.turns.last().unwrap().id;
    stream(
        &mut rt,
        &snapshot,
        revision,
        vec![
            SessionChange::MessageAdded {
                message: shaman_protocol::Message {
                    id: closing,
                    turn_id,
                    role: MessageRole::Agent,
                    status: MessageStatus::Completed,
                    content: "All done.".to_owned(),
                    model: None,
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                    truncated: false,
                    pictures: Vec::new(),
                    author: None,
                },
            },
            SessionChange::TurnStatusChanged {
                turn_id,
                status: TurnStatus::Completed,
                settled_at: Some(shaman_protocol::SessionTimestamp(2_000)),
            },
            SessionChange::SessionWorkingChanged {
                working_since: None,
            },
        ],
    );
    frames(&mut rt, 30);
    assert!(
        find(&rt, WORKING_INDICATOR).is_none(),
        "Working Indicator leaves when the Turn completes"
    );
    assert_eq!(said(&rt, closing), "All done.");
}

/// The one indicator's one spinner. Rune draws every spinner from the window's clock, so the same element staying
/// is a spinner that never jumps.
fn spinner(rt: &Runtime<Window>) -> String {
    assert_eq!(
        rt.elements()
            .iter()
            .filter(|e| e.key.as_deref() == Some(WORKING_INDICATOR))
            .count(),
        1
    );
    let mut spinners = crate::testing::within(rt, WORKING_INDICATOR)
        .into_iter()
        .filter(|element| element.role == "progressbar" && !element.exiting);
    let spinner = spinners.next().expect("the spinner is running");
    assert!(spinners.next().is_none(), "one spinner");
    spinner.path
}

fn advance_spinner(rt: &mut Runtime<Window>, before: &str) {
    rt.frame(1.0 / 60.0);
    assert_eq!(spinner(rt), before);
}

#[test]
fn a_collapsing_fold_brings_the_same_working_indicator_back_under_the_answer() {
    let (mut snapshot, turn, _) = reading::worked();
    snapshot.session.working_since = Some(SessionTimestamp(1_000));
    let (mut rt, _) = reading(&snapshot);
    let view = viewport_key(&SessionReference::new(Origin::Local, snapshot.session.id));
    let bottom = |rt: &Runtime<Window>, key: &str| crate::testing::rect(rt, key).bottom();
    let room = bottom(&rt, &view) - bottom(&rt, WORKING_INDICATOR);
    let (width, height) = rt.viewport();
    rt.set_viewport((width, height - room + 16.0), 2.0);
    frames(&mut rt, 30);
    let shut = bottom(&rt, WORKING_INDICATOR);
    let marker = marker_key(&reading::fold_key(turn));
    press(&mut rt, &marker);
    frames(&mut rt, 30);
    let mut last = bottom(&rt, WORKING_INDICATOR);
    assert!((last - bottom(&rt, &view)).abs() < 1.0 && last > shut + 5.0);
    let running = spinner(&rt);
    press(&mut rt, &marker);
    for _ in 0..30 {
        advance_spinner(&mut rt, &running);
        let now = bottom(&rt, WORKING_INDICATOR);
        assert!(
            now <= last + 0.5 && now >= shut - 1.0,
            "{last} to {now}, heading for {shut}"
        );
        last = now;
    }
    assert!((last - shut).abs() < 1.0);
}

#[test]
fn working_indicator_glides_down_then_locks_at_composer_as_short_transcript_overflows() {
    let (mut snapshot, answer) = conversation("Short to overflowing", 1);
    snapshot.session.status = shaman_protocol::SessionStatus::Active;
    snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    let (mut rt, _replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(
        Default::default(),
        snapshot.session.id,
    ));
    let view = element(&rt, &viewport).rect;
    let view_bottom = view[1] + view[3];
    let mut prev_top = element(&rt, WORKING_INDICATOR).rect[1];
    assert!(
        prev_top + MARKER_HEIGHT < view_bottom - 100.0,
        "starts well above the composer: prev_top={prev_top}, view_bottom={view_bottom}"
    );

    let mut revision = snapshot.revision.0;
    let mut reached_bottom = false;
    let running = spinner(&rt);
    let chunk = "\n\nAnother paragraph of streamed output that pushes the Working Indicator further down toward the composer.";
    for step in 0..24 {
        revision += 1;
        stream(&mut rt, &snapshot, revision, vec![appended(answer, chunk)]);
        for frame in 0..8 {
            advance_spinner(&mut rt, &running);
            let indicator = element(&rt, WORKING_INDICATOR).rect;
            let indicator_bottom = indicator[1] + indicator[3];
            assert!(
                indicator[1] >= prev_top - 0.5,
                "step {step} frame {frame}: Working Indicator jumped up from {prev_top} to {}",
                indicator[1]
            );
            if reached_bottom {
                assert!(
                    (indicator_bottom - view_bottom).abs() <= 0.5,
                    "step {step} frame {frame}: once at the composer, Working Indicator must stay fixed: \
                     indicator={indicator:?}, view_bottom={view_bottom}"
                );
            } else if (indicator_bottom - view_bottom).abs() <= 0.5 {
                reached_bottom = true;
            }
            prev_top = indicator[1];
        }
    }
    assert!(
        reached_bottom,
        "streamed enough lines for the Working Indicator to reach the composer"
    );
    // Give the whole answer room again. The same spinner moves back under the last row.
    rt.set_viewport((1280.0, 3200.0), 2.0);
    for _ in 0..45 {
        advance_spinner(&mut rt, &running);
        let top = crate::testing::rect(&rt, WORKING_INDICATOR).y;
        assert!(
            top >= prev_top - 0.5,
            "indicator reversed from {prev_top} to {top}"
        );
        prev_top = top;
    }
    let line = crate::testing::rect(&rt, WORKING_INDICATOR);
    assert!(line.bottom() < crate::testing::rect(&rt, &viewport).bottom() - 100.0);
    assert!((line.y - crate::testing::rect(&rt, &message_key(answer)).bottom()).abs() < 1.0);
    assert!(find(&rt, LATEST).is_none());
}

#[test]
fn scrolled_back_the_readers_place_holds_while_a_message_streams_in_below() {
    let (snapshot, answer) = conversation("Scrolled back", 40);
    let (mut rt, _replies) = reading(&snapshot);
    let viewport = viewport_key(&SessionReference::new(
        Default::default(),
        snapshot.session.id,
    ));
    let view = element(&rt, &viewport).rect;
    let (x, y) = (view[0] + view[2] / 2.0, view[1] + view[3] / 2.0);

    // Back a few screens, whichever way the wheel turns the list: the foot's row moves down as the reader goes back.
    let before = rt.presented(&message_key(answer)).map(|(rect, _)| rect[1]);
    rt.wheel(x, y, 40.0);
    rt.frame(1.0 / 60.0);
    let back = if rt.presented(&message_key(answer)).map(|(rect, _)| rect[1]) > before {
        40.0
    } else {
        -40.0
    };
    for _ in 0..60 {
        rt.wheel(x, y, back);
        rt.frame(1.0 / 60.0);
    }
    // Time passes as frames do: settling every motion at once would also settle the scroll at the foot it sticks to.
    frames(&mut rt, 60);
    let foot = rt.presented(&message_key(answer)).map(|(rect, _)| rect[1]);
    assert!(
        foot.is_none_or(|top| top > view[1] + view[3]),
        "the reader is back from the foot, which is out of view: {foot:?} below {view:?}"
    );
    // The row the reader is reading, in the middle of the view.
    let rows = rt
        .state
        .model
        .transcript_rows()
        .unwrap()
        .rows()
        .iter()
        .map(|row| row.key.to_string())
        .collect::<Vec<_>>();
    let reading = rt
        .element_at(x, y)
        .and_then(|picked| {
            picked
                .path()
                .split('/')
                .find(|part| rows.iter().any(|row| row == part))
                .map(str::to_owned)
        })
        .expect("a row stands in the middle of the view");
    let place = rt.presented(&reading).expect("drawn").0;
    rt.update(|window, tx| {
        assert!(window.run_command(
            shaman_client_model::commands::SemanticCommandId::RemoteAccessOpen,
            tx
        ));
    });
    frames(&mut rt, 15);
    rt.update(|window, tx| window.close_settings(tx));
    frames(&mut rt, 15);
    assert_eq!(rt.presented(&reading).expect("still drawn").0, place);

    let mut revision = snapshot.revision.0;
    for _ in 0..30 {
        revision += 1;
        stream(
            &mut rt,
            &snapshot,
            revision,
            vec![appended(answer, " more and more, below the reader.")],
        );
        rt.frame(1.0 / 60.0);
    }
    let added = MessageId::new();
    revision += 1;
    stream(
        &mut rt,
        &snapshot,
        revision,
        vec![SessionChange::MessageAdded {
            message: shaman_protocol::Message {
                id: added,
                turn_id: snapshot.turns.last().unwrap().id,
                role: MessageRole::Agent,
                status: MessageStatus::Streaming,
                content: "And another Message below.".to_owned(),
                model: None,
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                truncated: false,
                pictures: Vec::new(),
                author: None,
            },
        }],
    );
    frames(&mut rt, 600);

    assert_eq!(
        rt.presented(&reading).expect("still drawn").0[1],
        place[1],
        "{reading} stood where the reader left it"
    );
    assert!(said_in_model(&rt, answer).ends_with("below the reader."));
}

/// What the model holds of a Message, where the view may not have built its row.
fn said_in_model(rt: &Runtime<Window>, message: MessageId) -> String {
    rt.state
        .model
        .open()
        .snapshot()
        .and_then(|snapshot| snapshot.messages.iter().find(|m| m.id == message))
        .map(|message| message.content.clone())
        .unwrap_or_default()
}

#[test]
fn a_prompt_written_and_sent_asks_its_admission_and_stands_at_the_foot() {
    let (mut snapshot, _) = conversation("Sending", 2);
    // The Turn has settled, its answer written.
    snapshot.turns.last_mut().unwrap().status = TurnStatus::Completed;
    snapshot.messages.last_mut().unwrap().status = MessageStatus::Completed;
    let (mut rt, mut replies) = reading(&snapshot);

    press(&mut rt, "composer");
    rt.key(KeyEvent {
        key: Key::Text("Now draw the composer".to_owned()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "composer"), "Now draw the composer");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);

    let session = SessionReference::new(Default::default(), snapshot.session.id);
    let admitted = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt {
                session: to,
                request,
            }) if to == session => Some(request),
            _ => None,
        })
        .expect("sending asks the Session to admit the Prompt");
    assert_eq!(admitted.prompt.text, "Now draw the composer");
    assert_eq!(
        rt.state.composer.text, "",
        "the composer is emptied as it sends"
    );
    // The Prompt stands at the foot as it will be delivered, before the Server has said anything.
    let foot = rt
        .state
        .model
        .transcript_rows()
        .unwrap()
        .rows()
        .last()
        .copied()
        .unwrap();
    assert_eq!(
        foot.key.to_string(),
        format!("provisional-{}", admitted.prompt.id)
    );
    assert_eq!(
        text_of(&rt, &text_key(&foot.key.to_string())),
        "Now draw the composer"
    );
    assert_eq!(
        group_name(&rt, &foot.key.to_string()),
        ("You, not yet delivered".to_owned(), None),
        "drawn muted, and saying so"
    );
}

#[test]
fn a_prompt_with_nothing_in_it_is_refused_and_says_why() {
    let (snapshot, _) = conversation("Refused", 1);
    let (mut rt, mut replies) = reading(&snapshot);
    asked(&mut replies);

    press(&mut rt, "composer");
    rt.key(KeyEvent {
        key: Key::Text("   ".to_owned()),
        mods: Mods::default(),
    });
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);

    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(_))),
        "nothing is asked of the Session"
    );
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Prompt must contain non-whitespace text"
    );
    assert!(
        element(&rt, "composer-line").rect[1] < element(&rt, "composer").rect[1],
        "the composer line stands over the composer"
    );
}

/// Writes `text` into the composer, as the reader typing it would.
fn write(rt: &mut Runtime<Window>, text: &str) {
    press(rt, "composer");
    rt.key(KeyEvent {
        key: Key::Text(text.to_owned()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
}

/// Opens the listed Session `snapshot` and lands it as its attach answers.
fn open(rt: &mut Runtime<Window>, snapshot: &SessionSnapshot) {
    press(rt, &listed_key(&snapshot.session));
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference: SessionReference::new(Default::default(), snapshot.session.id),
            snapshot: Box::new(snapshot.clone()),
        },
    );
}

#[test]
fn each_session_keeps_its_own_draft_and_the_composer_shows_the_one_in_view() {
    let (first, _) = conversation("First", 1);
    let (second, _) = conversation("Second", 1);
    let (mut rt, mut replies) = listing(&[
        (first.session.clone(), "First"),
        (second.session.clone(), "Second"),
    ]);
    open(&mut rt, &first);
    write(&mut rt, "fix A");
    let in_first = rt.state.model.draft_in_view();
    assert_eq!(
        rt.state.model.drafts().text(&in_first),
        "fix A",
        "the model holds the draft as it is written"
    );

    open(&mut rt, &second);
    assert_eq!(
        text_of(&rt, "composer"),
        "",
        "the second Session's draft is its own"
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::AdmitPrompt { .. }))),
        "nothing written to the first is sent to the second"
    );

    open(&mut rt, &first);
    assert_eq!(
        text_of(&rt, "composer"),
        "fix A",
        "and the first's waits for it"
    );
}

#[test]
fn a_prompt_the_model_gives_back_lands_in_the_composer() {
    // A Session at work, as its Server says, whose Turn has not been read yet.
    let mut snapshot = fixtures::snapshot(&fixtures::session(), "Given back");
    snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let (mut rt, mut replies) = reading(&snapshot);
    write(&mut rt, "Go");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    let prompt = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request.prompt),
            _ => None,
        })
        .expect("the Prompt is sent");
    assert_eq!(text_of(&rt, "composer"), "");

    // The Session holds it waiting, the reader interrupts, and the Server withdraws it with the Turn.
    let holding = |status| {
        let mut next = snapshot.clone();
        next.revision = SessionRevision(next.revision.0 + 1);
        next.prompts.push(shaman_protocol::Prompt {
            id: prompt.id,
            text: prompt.text.clone(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: shaman_protocol::PromptDelivery::Steer,
            admission_order: shaman_protocol::PromptOrder(1),
            status,
            withdrawal: None,
            author: None,
            taken: None,
            refused_in: None,
        });
        next
    };
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(holding(
            shaman_protocol::PromptStatus::Pending,
        ))),
    );
    rt.update(|window, _| {
        // The interrupt's two presses, which no control of the first window makes yet.
        let moment = std::time::Instant::now();
        for act in [
            shaman_client_model::entrance::ReaderAct::RequestInterrupt(moment),
            shaman_client_model::entrance::ReaderAct::ConfirmInterrupt(moment),
        ] {
            let _ = window
                .model
                .apply(shaman_client_model::entrance::ClientEvent::Reader(act));
        }
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(holding(
            shaman_protocol::PromptStatus::Cancelled,
        ))),
    );

    assert_eq!(
        text_of(&rt, "composer"),
        "Go",
        "given back into the empty composer"
    );
}

/// The reader writes `text` in the open Session and sends it with Return, and the Session reports it waiting:
/// answers the Session holding it.
fn sent_waiting(
    rt: &mut Runtime<Window>,
    replies: &mut Replies,
    snapshot: &SessionSnapshot,
    text: &str,
) -> SessionSnapshot {
    write(rt, text);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    let prompt = asked(replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Model(ClientTransition::AdmitPrompt { request, .. }) => Some(request.prompt),
            _ => None,
        })
        .expect("the Prompt is sent");
    let mut held = snapshot.clone();
    held.revision = SessionRevision(snapshot.revision.0 + 1);
    held.prompts.push(shaman_protocol::Prompt {
        id: prompt.id,
        text: prompt.text.clone(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: shaman_protocol::PromptDelivery::Steer,
        admission_order: shaman_protocol::PromptOrder(1),
        status: shaman_protocol::PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    });
    hand(
        rt,
        RuntimeEvent::Session(SessionEvent::snapshot(held.clone())),
    );
    held
}

/// `held` as the next Server reads it: every Prompt still waiting withdrawn.
fn withdrawn(held: &SessionSnapshot) -> SessionSnapshot {
    let mut restored = held.clone();
    restored.revision = SessionRevision(held.revision.0 + 1);
    restored.session.working_since = None;
    for prompt in &mut restored.prompts {
        if prompt.status == shaman_protocol::PromptStatus::Pending {
            prompt.status = shaman_protocol::PromptStatus::Cancelled;
        }
    }
    restored
}

/// A Session at work, whose Prompts wait behind its Turn, and the window reading it.
fn reading_at_work() -> (SessionSnapshot, Runtime<Window>, Replies) {
    let mut snapshot = fixtures::snapshot(&fixtures::session(), "At work");
    snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let (rt, replies) = reading(&snapshot);
    (snapshot, rt, replies)
}

#[test]
fn a_server_replaced_in_a_run_keeps_the_reader_in_the_session_its_stream_reads_afresh() {
    let (snapshot, mut rt, mut replies) = reading_at_work();
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    let held = sent_waiting(&mut rt, &mut replies, &snapshot, "Go");
    write(&mut rt, "half written");
    asked(&mut replies);

    // The run's managed client follows its Server to the one replacing it.
    crate::testing::land(
        &mut rt,
        crate::testing::server(shaman_client_model::events::ManagedEvent::Recovering(
            shaman_client_model::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::ZERO,
                unreachable: None,
            },
        )),
    );
    crate::testing::land(&mut rt, crate::testing::answered_as(uuid::Uuid::new_v4()));

    assert_eq!(text_of(&rt, "band-title"), "At work");
    assert_eq!(text_of(&rt, "composer"), "half written");
    assert!(
        !asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(
                RuntimeRequest::EndSubscription
                    | RuntimeRequest::LeaveSession
                    | RuntimeRequest::Detach
            )
        )),
        "nothing of the Session's stream is let go of"
    );

    // The old Server's stream ends, and is asked for again of the new one, which reads the Session afresh.
    hand(&mut rt, RuntimeEvent::SessionStreamEnded);
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Subscribe(asked)) if *asked == reference
        )),
        "the open Session's stream is asked for again"
    );
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::snapshot(withdrawn(&held))),
    );
    assert_eq!(text_of(&rt, "band-title"), "At work");
    assert_eq!(
        text_of(&rt, "composer"),
        "half written",
        "what the stop withdrew waits in history behind the draft"
    );
    let key = rt.state.model.draft_in_view();
    rt.update(|window, _| {
        let draft = window.model.drafts_mut().draft_mut(key);
        assert!(draft.recall_previous().is_some());
        assert_eq!(draft.text(), "Go");
    });
}

/// "Start server" after a Manual stop: the run's end told the model its Server was lost, and the next run's reading
/// of the open Session is judged as after that loss.
#[test]
fn start_server_after_a_stop_gives_back_what_the_stop_withdrew() {
    let (snapshot, mut rt, mut replies) = reading_at_work();
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    let held = sent_waiting(&mut rt, &mut replies, &snapshot, "Go");
    assert_eq!(text_of(&rt, "composer"), "");

    crate::testing::land(&mut rt, crate::start::StartEvent::Stopped);
    press(&mut rt, "start-server");
    let mut replies = crate::testing::running_as(&mut rt, uuid::Uuid::new_v4());
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(asked)) if *asked == reference
        )),
        "the Session open is attached afresh"
    );
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(withdrawn(&held)),
        },
    );

    assert_eq!(text_of(&rt, "band-title"), "At work");
    assert_eq!(
        text_of(&rt, "composer"),
        "Go",
        "given back into the empty composer, once"
    );
}

/// "Start server" after a Manual stop, where the Server it brings does not hold the Session open: the reader goes to
/// the list, with their draft.
#[test]
fn start_server_after_a_stop_sends_the_reader_to_the_list_where_the_session_is_not_held() {
    let (snapshot, mut rt, _) = reading_at_work();
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    write(&mut rt, "half written");

    crate::testing::land(&mut rt, crate::start::StartEvent::Stopped);
    press(&mut rt, "start-server");
    let mut replies = crate::testing::running_as(&mut rt, uuid::Uuid::new_v4());
    asked(&mut replies);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference,
            failure: shaman_client_model::session::AttachFailure {
                error: "Session not found".to_owned(),
                session_not_found: true,
                remote_unreachable: false,
            },
        },
    );

    assert_eq!(text_of(&rt, "band-title"), crate::band::NEW_SESSION);
    assert!(find(&rt, "landing").is_some(), "the reader is on the list");
    assert_eq!(
        rt.state
            .model
            .drafts()
            .text(&shaman_client_model::draft::DraftKey::Landing),
        "half written"
    );
    assert!(
        asked(&mut replies)
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::EndSubscription))),
        "what the run held of the Session is let go of"
    );
}

/// The reopening's attach may answer before the run's Server is heard to answer, as both cross from the run apart:
/// it is asked again once that Server answers, and judged against it then.
#[test]
fn a_reopening_that_fails_before_the_server_answers_is_asked_again_and_judged_then() {
    let (snapshot, mut rt, _) = reading_at_work();
    let reference = SessionReference::new(Default::default(), snapshot.session.id);
    write(&mut rt, "half written");
    let not_found = || RuntimeEvent::SessionAttachFailed {
        reference: reference.clone(),
        failure: shaman_client_model::session::AttachFailure {
            error: "Session not found".to_owned(),
            session_not_found: true,
            remote_unreachable: false,
        },
    };

    crate::testing::land(&mut rt, crate::start::StartEvent::Stopped);
    press(&mut rt, "start-server");
    let (replier, mut replies) = shaman_client_runtime::replies();
    crate::testing::land(&mut rt, crate::start::StartEvent::Running(replier));
    crate::testing::land(
        &mut rt,
        crate::testing::server(shaman_client_model::events::ManagedEvent::Connecting),
    );
    asked(&mut replies);
    hand(&mut rt, not_found());
    assert_eq!(
        rt.state.model.open().route(),
        Some(&reference),
        "not judged before it is known which Server answers"
    );

    crate::testing::land(&mut rt, crate::testing::answered_as(uuid::Uuid::new_v4()));
    crate::testing::land(
        &mut rt,
        crate::testing::settings(shaman_protocol::AppearanceMode::System),
    );
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Attach(asked)) if *asked == reference
        )),
        "the attach is asked again of the Server that answered"
    );
    hand(&mut rt, not_found());

    assert_eq!(text_of(&rt, "band-title"), crate::band::NEW_SESSION);
    assert_eq!(
        rt.state
            .model
            .drafts()
            .text(&shaman_client_model::draft::DraftKey::Landing),
        "half written"
    );
}

#[test]
fn after_a_run_ends_try_again_stays_in_the_open_session_and_reads_it_live_again() {
    let (snapshot, answer) = conversation("Stays open", 1);
    let (mut rt, _) = reading(&snapshot);
    let reference = SessionReference::new(Default::default(), snapshot.session.id);

    crate::testing::land(
        &mut rt,
        crate::start::StartEvent::Failed(crate::start::StartFailure {
            cause: crate::start::Cause::Ended,
            error: Some("the managed client stopped".to_owned()),
            log: None,
            log_tail: None,
        }),
    );
    assert_eq!(
        text_of(&rt, "failure-title"),
        crate::whole_window::RUN_ENDED
    );
    press(&mut rt, "try-again");
    // The same Server answers the next start: its run begins and the Session open is attached again.
    let mut replies = running(&mut rt);
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(asked)) if *asked == reference
        )),
        "the Session open is attached again"
    );
    assert_eq!(text_of(&rt, "band-title"), "Stays open");
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot.clone()),
        },
    );
    stream(
        &mut rt,
        &snapshot,
        snapshot.revision.0 + 1,
        vec![appended(answer, ", again")],
    );
    assert_eq!(
        said(&rt, answer),
        "The window draws the rows the model keeps, again"
    );
}

#[test]
fn after_a_run_ends_as_its_session_cannot_be_read_try_again_goes_back_to_the_list() {
    let (snapshot, _) = conversation("Unreadable", 1);
    let (mut rt, _) = reading(&snapshot);

    crate::testing::land(
        &mut rt,
        crate::start::StartEvent::Failed(crate::start::StartFailure {
            cause: crate::start::Cause::SessionUnreadable,
            error: Some("Session event stream failed: unreadable".to_owned()),
            log: None,
            log_tail: None,
        }),
    );
    assert_eq!(
        text_of(&rt, "failure-title"),
        crate::whole_window::SESSION_UNREADABLE
    );
    press(&mut rt, "try-again");
    let mut replies = running(&mut rt);

    let asks = asked(&mut replies);
    assert!(
        !asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(_) | RuntimeRequest::Subscribe(_))
        )),
        "the Session that could not be read is not read again by itself"
    );
    assert!(find(&rt, "landing").is_some(), "the reader is on the list");
    assert!(
        asks.iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ListSessions(_)))),
        "which is listed afresh, to open it again from"
    );
}

#[test]
fn a_keystroke_elsewhere_in_the_draft_keeps_what_the_draft_binds() {
    let (snapshot, _) = conversation("Bound", 1);
    let (mut rt, _) = reading(&snapshot);
    // A draft the model holds binding a picture's label, as one given back with its Attachment would.
    rt.update(|window, _| {
        let key = window.model.draft_in_view();
        window
            .model
            .drafts_mut()
            .draft_mut(key)
            .insert_attachment(0..0, shaman_protocol::AttachmentId::of_bytes(b"a picture"))
            .expect("the start is a span");
        window.show_draft();
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "composer"), "[Image 1] ");

    write(&mut rt, "look");

    let draft = rt
        .state
        .model
        .drafts()
        .get(&rt.state.model.draft_in_view())
        .expect("the draft is held");
    assert!(draft.text().contains("[Image 1]"), "{:?}", draft.text());
    assert!(draft.text().contains("look"), "{:?}", draft.text());
    assert_eq!(draft.bindings().iter().count(), 1, "the label stays bound");
}

mod accessibility;
mod markdown_copy;
mod opening;
mod reading;

#[test]
fn a_watch_outcome_says_how_its_watch_settled_beside_its_glyph() {
    use shaman_protocol::{Activity, ActivityId, WatchOutcomeStatus};

    let mut snapshot = fixtures::snapshot(&fixtures::session(), "Watching");
    let turn = fixtures::turn(TurnStatus::Active);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    let outcome = |status, description: &str, summary: Option<&str>| Activity::WatchOutcome {
        id: ActivityId::new(),
        turn_id,
        status,
        description: description.to_owned(),
        summary: summary.map(str::to_owned),
    };
    let described = fixtures::act(
        &mut snapshot,
        outcome(WatchOutcomeStatus::Completed, "cargo check", None),
    );
    let summarised = fixtures::act(
        &mut snapshot,
        outcome(
            WatchOutcomeStatus::Failed,
            "cargo test",
            Some("Exit code 101"),
        ),
    );
    let bare = fixtures::act(
        &mut snapshot,
        outcome(WatchOutcomeStatus::Stopped, "  ", Some(" ")),
    );
    let multiline = fixtures::act(
        &mut snapshot,
        outcome(
            WatchOutcomeStatus::Completed,
            "python3",
            Some("Background command \"python3 - <<'EOF'\np='a.rs'\nEOF\" completed (exit code 0)"),
        ),
    );

    let (mut rt, _replies) = reading(&snapshot);
    // The outcomes stand behind their Turn's fold.
    rt.update(move |window, _| window.toggle_turn(turn_id));
    rt.frame(0.0);

    let line = |id| text_of(&rt, &text_key(&UnitKey::Activity(id).to_string()));
    assert_eq!(line(described), "\"cargo check\" completed");
    assert_eq!(line(summarised), "Exit code 101");
    assert_eq!(line(bare), "Watch stopped");
    assert_eq!(
        line(multiline),
        "Background command \"python3 - <<'EOF' p='a.rs' EOF\" completed (exit code 0)"
    );
}

/// A Session holding one settled Turn whose Prompt invokes [`fixtures::INVOKING`]'s Skills, and that Prompt's id.
fn invoking() -> (SessionSnapshot, MessageId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Invoking");
    let prompt = fixtures::invoked(&mut snapshot);
    (snapshot, prompt)
}

#[test]
fn a_sent_prompt_pills_each_skill_it_invokes_where_it_is_written() {
    let (snapshot, prompt) = invoking();
    let message = snapshot
        .messages
        .iter()
        .find(|message| message.id == prompt)
        .unwrap();
    let (said, skills) = fixtures::INVOKING;
    let bindings = TextBindings::from_message(message);

    let pilled = pilled_spans(&message.content, &bindings)
        .map(|binding| &said[binding.span.clone()])
        .collect::<Vec<_>>();
    assert_eq!(pilled, skills);
    // A span no longer reading as its Skill, as in words cut short before it, is drawn as the words it is.
    let cut = &said[..said.find("$lint").unwrap() + 2];
    let pilled = pilled_spans(cut, &bindings)
        .map(|binding| &cut[binding.span.clone()])
        .collect::<Vec<_>>();
    assert_eq!(pilled, ["$review"]);
}

#[test]
fn a_sent_prompts_pills_take_room_in_its_bubble_and_read_as_its_words() {
    let (snapshot, prompt) = invoking();
    let (rt, _replies) = reading(&snapshot);
    let mut unbound = snapshot.clone();
    for message in &mut unbound.messages {
        message.skill_invocations.clear();
    }
    let (plain, _replies) = reading(&unbound);

    // Rune lays each pill out as an isolate, its marks (FSI, PDI) around it in what is drawn and left out of a copy.
    let (words, skills) = fixtures::INVOKING;
    let mut pilled = words.to_owned();
    for skill in skills {
        pilled = pilled.replace(skill, &format!("\u{2068}{skill}\u{2069}"));
    }
    assert_eq!(said(&rt, prompt), pilled);
    assert_eq!(said(&plain, prompt), words);
    let width = |rt: &Runtime<Window>| {
        element(rt, &text_key(&message_key(prompt)))
            .text_size
            .expect("the Prompt's words are laid out")[0]
    };
    assert!(
        width(&rt) > width(&plain),
        "each pill's chip takes room in the line: {} against {}",
        width(&rt),
        width(&plain)
    );
}
