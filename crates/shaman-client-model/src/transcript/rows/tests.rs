//! The rows a Transcript is drawn as, with no Server: a Session landed and
//! streamed into, and which rows there are, what each is keyed by and when
//! its revision moves read out.

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Message, MessageId, MessageRole, MessageStatus,
    SessionChange, SessionRevision, SessionSnapshot, SessionUpdate, TranscriptItem, TurnId,
    TurnStatus,
};

use crate::{
    client::ClientModel,
    entrance::ClientEvent,
    events::SessionEvent,
    fixtures::{apply, moment, open_on, snapshot, turn},
    transcript::{RowKey, TranscriptRow, TranscriptUnit, UnitKey},
};

fn message(turn_id: TurnId, role: MessageRole, status: MessageStatus, content: &str) -> Message {
    Message {
        id: MessageId::new(),
        turn_id,
        role,
        status,
        content: content.to_owned(),
        model: None,
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        truncated: false,
        pictures: Vec::new(),
        author: None,
    }
}

/// A Session of one Turn still working, its Prompt's Message and the Agent's
/// answer streaming.
fn streaming() -> SessionSnapshot {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    let asked = message(
        working.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Hello",
    );
    let answer = message(
        working.id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "Hi",
    );
    session.transcript = vec![
        TranscriptItem::Message {
            message_id: asked.id,
        },
        TranscriptItem::Message {
            message_id: answer.id,
        },
    ];
    session.turns.push(working);
    session.messages = vec![asked, answer];
    session
}

/// Lands `changes` on the open Session as its stream would, as `revision`.
fn stream(
    model: &mut ClientModel,
    session: &SessionSnapshot,
    revision: u64,
    changes: Vec<SessionChange>,
) {
    apply(
        model,
        ClientEvent::Session {
            event: SessionEvent::Updated(SessionUpdate {
                session_id: session.session.id,
                revision: SessionRevision(revision),
                changes,
            }),
            moment: moment(),
        },
    );
}

fn detailed_transcript(session: &SessionSnapshot) -> ClientModel {
    let mut model = open_on(session);
    let mut settings = shaman_protocol::SettingsSnapshot::default();
    settings.settings.transcript.compact_progress = false;
    apply(
        &mut model,
        ClientEvent::SettingsReported(Box::new(settings)),
    );
    model
}

fn rows(model: &ClientModel) -> Vec<TranscriptRow> {
    model
        .transcript_rows()
        .expect("a Session is open")
        .rows()
        .to_vec()
}

fn keys_version(model: &ClientModel) -> crate::transcript::KeysVersion {
    model
        .transcript_rows()
        .expect("a Session is open")
        .keys_version()
}

#[test]
fn a_session_landed_is_one_row_a_unit_keyed_by_what_it_holds() {
    let session = streaming();
    let model = open_on(&session);

    let rows = rows(&model);
    assert_eq!(
        rows.iter().map(|row| row.key).collect::<Vec<_>>(),
        [
            unit(UnitKey::Message(session.messages[0].id)),
            unit(UnitKey::Message(session.messages[1].id)),
        ]
    );
    // Each row's unit is found by its place.
    let content = model.read_transcript_unit(1, |unit| match unit {
        TranscriptUnit::Message(message, _) => message.content.clone(),
        other => panic!("not a Message: {other:?}"),
    });
    assert_eq!(content.as_deref(), Some("Hi"));
    assert_eq!(model.read_transcript_unit(2, |_| ()), None);
}

#[test]
fn a_message_streaming_moves_its_own_row_alone_and_keeps_every_key() {
    let session = streaming();
    let mut model = open_on(&session);
    let before = rows(&model);
    let version = keys_version(&model);

    stream(
        &mut model,
        &session,
        session.revision.0 + 1,
        vec![SessionChange::MessageContentAppended {
            message_id: session.messages[1].id,
            content: " there".to_owned(),
        }],
    );

    let after = rows(&model);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0], "the Prompt's row has not moved");
    assert_eq!(
        after[1].key, before[1].key,
        "the streaming row keeps its key"
    );
    assert_ne!(after[1].revision, before[1].revision, "and is drawn again");
    assert_eq!(keys_version(&model), version);

    // A revision only the Session's own state moves, leaving every entry
    // where it was, draws nothing again.
    stream(
        &mut model,
        &session,
        session.revision.0 + 2,
        vec![SessionChange::TitleChanged {
            title: "Greetings".to_owned(),
            title_pending: false,
            icon: None,
        }],
    );
    assert_eq!(rows(&model), after);
}

#[test]
fn a_message_added_appends_a_row_and_leaves_the_keys_version() {
    let session = streaming();
    let mut model = detailed_transcript(&session);
    let before = rows(&model);
    let version = keys_version(&model);
    let added = message(
        session.turns[0].id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "And more",
    );

    stream(
        &mut model,
        &session,
        session.revision.0 + 1,
        vec![SessionChange::MessageAdded {
            message: added.clone(),
        }],
    );

    let after = rows(&model);
    assert_eq!(
        &after[..2],
        &before[..],
        "the rows above stand as they were"
    );
    assert_eq!(
        after[2].key,
        unit(UnitKey::Message(added.id)),
        "the foot is the new row"
    );
    assert_eq!(keys_version(&model), version, "only appended");
}

#[test]
fn a_fresh_snapshot_draws_every_row_again() {
    let session = streaming();
    let mut model = open_on(&session);
    let before = rows(&model);
    // The same Session read afresh, as after its stream dropped, the Agent
    // having written more meanwhile.
    let mut again = session.clone();
    again.revision = SessionRevision(session.revision.0 + 5);
    again.messages[1]
        .content
        .push_str(" there, written while away");

    apply(
        &mut model,
        ClientEvent::Session {
            event: SessionEvent::snapshot(again),
            moment: moment(),
        },
    );

    let after = rows(&model);
    assert_eq!(
        after.iter().map(|row| row.key).collect::<Vec<_>>(),
        before.iter().map(|row| row.key).collect::<Vec<_>>()
    );
    for (after, before) in after.iter().zip(&before) {
        assert_ne!(
            after.revision, before.revision,
            "{:?} kept its drawing",
            after.key
        );
    }
}

/// A command of `turn_id`'s, settled as `status`.
fn command(turn_id: TurnId, status: ActivityStatus) -> Activity {
    Activity::Command {
        read: None,
        id: ActivityId::new(),
        turn_id,
        status,
        command: "ls".to_owned(),
        cwd: None,
        output: "a\nb".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    }
}

/// A Session of one settled Turn: its Prompt, a command, a steer, another
/// command and the answer, in that order.
fn settled_with_a_steer() -> SessionSnapshot {
    let mut session = snapshot();
    let mut settled = turn(None, TurnStatus::Completed);
    settled.settled_at = Some(shaman_protocol::SessionTimestamp(2_000));
    let asked = message(
        settled.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Build it",
    );
    let steer = message(
        settled.id,
        MessageRole::User,
        MessageStatus::Completed,
        "And test it",
    );
    let answer = message(
        settled.id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Done",
    );
    let built = command(settled.id, ActivityStatus::Completed);
    let tested = command(settled.id, ActivityStatus::Completed);
    session.transcript = vec![
        TranscriptItem::Message {
            message_id: asked.id,
        },
        TranscriptItem::Activity {
            activity_id: built.id(),
        },
        TranscriptItem::Message {
            message_id: steer.id,
        },
        TranscriptItem::Activity {
            activity_id: tested.id(),
        },
        TranscriptItem::Message {
            message_id: answer.id,
        },
    ];
    session.turns.push(settled);
    session.messages = vec![asked, steer, answer];
    session.activities = vec![built, tested];
    session
}

fn toggle_turn(model: &ClientModel, turn_id: TurnId) {
    model
        .view(model.open().reference().unwrap())
        .unwrap()
        .toggle_turn(turn_id);
}

/// Every row's key and what each of its units is, as its key says, in reading
/// order.
fn contents(model: &ClientModel) -> Contents {
    rows(model)
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let units = model
                .read_transcript_row(index, |units| {
                    units.iter().map(TranscriptUnit::key).collect()
                })
                .expect("the row stands");
            (row.key, units)
        })
        .collect()
}

fn unit(key: UnitKey) -> RowKey {
    RowKey::Unit(key)
}

/// Every row's key and what its units are, in reading order.
type Contents = Vec<(RowKey, Vec<UnitKey>)>;

/// Opens the fold of `turn_id` and shuts it again, holding that no row's key
/// moves either way, that the rows drawn again are the fold's own and its
/// later runs' and no other, and that shut again it is as it was. Answers
/// what the rows held shut and open.
fn opens_in_place(model: &ClientModel, turn_id: TurnId) -> (Contents, Contents) {
    let shut = rows(model);
    let shut_contents = contents(model);
    let version = keys_version(model);

    toggle_turn(model, turn_id);
    let opened = rows(model);
    let open_contents = contents(model);
    assert_eq!(
        opened.iter().map(|row| row.key).collect::<Vec<_>>(),
        shut.iter().map(|row| row.key).collect::<Vec<_>>(),
        "opening it moves no key"
    );
    assert_eq!(keys_version(model), version);
    for (index, (was, is)) in shut.iter().zip(&opened).enumerate() {
        let the_folds = match was.key {
            RowKey::Unit(UnitKey::TurnFold(turn)) => turn == turn_id,
            RowKey::FoldRun(_) => true,
            RowKey::Unit(_) => false,
        };
        assert_eq!(
            was.revision != is.revision,
            the_folds,
            "row {index}, {:?}: only the fold's rows are drawn again",
            was.key
        );
    }

    toggle_turn(model, turn_id);
    assert_eq!(
        contents(model),
        shut_contents,
        "shut again, it is as it was"
    );
    assert_eq!(
        rows(model)
            .iter()
            .map(|row| (row.key, row.revision))
            .collect::<Vec<_>>(),
        shut.iter()
            .map(|row| (row.key, row.revision))
            .collect::<Vec<_>>()
    );
    assert_eq!(keys_version(model), version);
    (shut_contents, open_contents)
}

#[test]
fn a_steer_among_the_work_stands_outside_the_fold_open_or_shut() {
    let session = settled_with_a_steer();
    let turn_id = session.turns[0].id;
    let [asked, steer, answer] = [0, 1, 2].map(|at| session.messages[at].id);
    let [built, tested] = [0, 1].map(|at| session.activities[at].id());
    let model = open_on(&session);

    let (shut, open) = opens_in_place(&model, turn_id);
    let later_run = RowKey::FoldRun(UnitKey::Activity(tested));
    assert_eq!(
        shut,
        [
            (unit(UnitKey::Message(asked)), vec![UnitKey::Message(asked)]),
            (
                unit(UnitKey::TurnFold(turn_id)),
                vec![UnitKey::TurnFold(turn_id)]
            ),
            (unit(UnitKey::Message(steer)), vec![UnitKey::Message(steer)]),
            (later_run, vec![]),
            (
                unit(UnitKey::Message(answer)),
                vec![UnitKey::Message(answer)]
            ),
        ],
        "shut, the work after the steer has its row, holding nothing"
    );
    assert_eq!(
        open,
        [
            (unit(UnitKey::Message(asked)), vec![UnitKey::Message(asked)]),
            (
                unit(UnitKey::TurnFold(turn_id)),
                vec![UnitKey::TurnFold(turn_id), UnitKey::Group(built)]
            ),
            (unit(UnitKey::Message(steer)), vec![UnitKey::Message(steer)]),
            (later_run, vec![UnitKey::Group(tested)]),
            (
                unit(UnitKey::Message(answer)),
                vec![UnitKey::Message(answer)]
            ),
        ],
        "open, the work before the steer, the steer, the work after it, as it happened"
    );
}

#[test]
fn an_entry_no_fold_holds_among_the_work_stands_where_it_is_open_or_shut() {
    // An Agent Message with nothing in it is no entry of a fold's, and the
    // fold does not keep it outside either; it is planned as a unit where it
    // stands, as the TUI draws it, and breaks the fold's work there.
    let mut session = settled_with_a_steer();
    let turn_id = session.turns[0].id;
    let said_nothing = message(turn_id, MessageRole::Agent, MessageStatus::Completed, "");
    session.transcript[2] = TranscriptItem::Message {
        message_id: said_nothing.id,
    };
    let [asked, _, answer] = [0, 1, 2].map(|at| session.messages[at].id);
    session.messages[1] = said_nothing.clone();
    let [built, tested] = [0, 1].map(|at| session.activities[at].id());
    let model = open_on(&session);

    let (shut, open) = opens_in_place(&model, turn_id);
    let later_run = RowKey::FoldRun(UnitKey::Activity(tested));
    assert_eq!(
        shut,
        [
            (unit(UnitKey::Message(asked)), vec![UnitKey::Message(asked)]),
            (
                unit(UnitKey::TurnFold(turn_id)),
                vec![UnitKey::TurnFold(turn_id)]
            ),
            (
                unit(UnitKey::Message(said_nothing.id)),
                vec![UnitKey::Message(said_nothing.id)]
            ),
            (later_run, vec![]),
            (
                unit(UnitKey::Message(answer)),
                vec![UnitKey::Message(answer)]
            ),
        ]
    );
    assert_eq!(
        open[1..4],
        [
            (
                unit(UnitKey::TurnFold(turn_id)),
                vec![UnitKey::TurnFold(turn_id), UnitKey::Group(built)]
            ),
            (
                unit(UnitKey::Message(said_nothing.id)),
                vec![UnitKey::Message(said_nothing.id)]
            ),
            (later_run, vec![UnitKey::Group(tested)]),
        ]
    );
}

#[test]
fn work_after_the_answer_opens_after_the_answer() {
    let mut session = snapshot();
    let mut stopped = turn(None, TurnStatus::Interrupted);
    stopped.settled_at = Some(shaman_protocol::SessionTimestamp(2_000));
    let asked = message(
        stopped.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Fix it",
    );
    let said = message(
        stopped.id,
        MessageRole::Agent,
        MessageStatus::Completed,
        "Let me check the tests",
    );
    let looked = command(stopped.id, ActivityStatus::Completed);
    let checking = command(stopped.id, ActivityStatus::Interrupted);
    session.transcript = vec![
        TranscriptItem::Message {
            message_id: asked.id,
        },
        TranscriptItem::Activity {
            activity_id: looked.id(),
        },
        TranscriptItem::Message {
            message_id: said.id,
        },
        TranscriptItem::Activity {
            activity_id: checking.id(),
        },
    ];
    let turn_id = stopped.id;
    session.turns.push(stopped);
    session.messages = vec![asked.clone(), said.clone()];
    session.activities = vec![looked.clone(), checking.clone()];
    let model = open_on(&session);

    let (_, open) = opens_in_place(&model, turn_id);
    assert_eq!(
        open,
        [
            (
                unit(UnitKey::Message(asked.id)),
                vec![UnitKey::Message(asked.id)]
            ),
            (
                unit(UnitKey::TurnFold(turn_id)),
                vec![UnitKey::TurnFold(turn_id), UnitKey::Group(looked.id())]
            ),
            (
                unit(UnitKey::Message(said.id)),
                vec![UnitKey::Message(said.id)]
            ),
            (
                RowKey::FoldRun(UnitKey::Activity(checking.id())),
                vec![UnitKey::Group(checking.id())]
            ),
        ]
    );
}

#[test]
fn a_turn_still_working_after_an_open_fold_keeps_its_rows() {
    let mut session = settled_with_a_steer();
    let settled = session.turns[0].id;
    let working = turn(None, TurnStatus::Active);
    let next = message(
        working.id,
        MessageRole::User,
        MessageStatus::Completed,
        "Now ship it",
    );
    let shipping = command(working.id, ActivityStatus::Active);
    let replying = message(
        working.id,
        MessageRole::Agent,
        MessageStatus::Streaming,
        "Shipping",
    );
    session.transcript.extend([
        TranscriptItem::Message {
            message_id: next.id,
        },
        TranscriptItem::Activity {
            activity_id: shipping.id(),
        },
        TranscriptItem::Message {
            message_id: replying.id,
        },
    ]);
    session.turns.push(working);
    session.messages.extend([next.clone(), replying.clone()]);
    session.activities.push(shipping.clone());
    let model = detailed_transcript(&session);

    let (_, open) = opens_in_place(&model, settled);
    assert_eq!(
        open[5..],
        [
            (
                unit(UnitKey::Message(next.id)),
                vec![UnitKey::Message(next.id)]
            ),
            (
                unit(UnitKey::Group(shipping.id())),
                vec![UnitKey::Group(shipping.id())]
            ),
            (
                unit(UnitKey::Message(replying.id)),
                vec![UnitKey::Message(replying.id)]
            ),
        ],
        "the working Turn's units stand as rows of their own after the fold's"
    );
}

#[test]
fn a_group_opening_brings_rows_between_others_and_moves_the_keys_version() {
    let mut session = streaming();
    // A run of two commands before the answer, in the Turn still working.
    let working = session.turns[0].id;
    let first = command(working, ActivityStatus::Completed);
    let second = command(working, ActivityStatus::Completed);
    session.transcript.insert(
        1,
        TranscriptItem::Activity {
            activity_id: first.id(),
        },
    );
    session.transcript.insert(
        2,
        TranscriptItem::Activity {
            activity_id: second.id(),
        },
    );
    session.activities = vec![first.clone(), second];
    let model = detailed_transcript(&session);
    let collapsed = rows(&model);
    let version = keys_version(&model);
    assert_eq!(collapsed[1].key, unit(UnitKey::Group(first.id())));

    model
        .view(model.open().reference().unwrap())
        .unwrap()
        .expand_group(first.id());

    let opened = rows(&model);
    assert_eq!(
        opened.len(),
        collapsed.len() + 2,
        "its two members, each a row: {opened:?}"
    );
    assert_ne!(keys_version(&model), version, "rows came between others");
}
