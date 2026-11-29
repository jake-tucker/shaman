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
    transcript::{TranscriptRow, TranscriptUnit, UnitKey},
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
            UnitKey::Message(session.messages[0].id),
            UnitKey::Message(session.messages[1].id),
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
            icon: None,
        }],
    );
    assert_eq!(rows(&model), after);
}

#[test]
fn a_message_added_appends_a_row_and_leaves_the_keys_version() {
    let session = streaming();
    let mut model = open_on(&session);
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
        UnitKey::Message(added.id),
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

/// What each unit of the row at `index` is, as its key says.
fn row_keys(model: &ClientModel, index: usize) -> Vec<UnitKey> {
    model
        .read_transcript_row(index, |units| {
            units.iter().map(TranscriptUnit::key).collect()
        })
        .expect("the row stands")
}

fn toggle_turn(model: &ClientModel, turn_id: TurnId) {
    model
        .view(model.open().reference().unwrap())
        .unwrap()
        .toggle_turn(turn_id);
}

#[test]
fn a_turn_fold_is_one_row_its_marker_and_the_work_it_opens_onto() {
    let session = settled_with_a_steer();
    let turn_id = session.turns[0].id;
    let [asked, steer, answer] = [0, 1, 2].map(|at| session.messages[at].id);
    let [built, tested] = [0, 1].map(|at| session.activities[at].id());
    let model = open_on(&session);
    let folded = rows(&model);
    let version = keys_version(&model);
    assert_eq!(
        folded.iter().map(|row| row.key).collect::<Vec<_>>(),
        [
            UnitKey::Message(asked),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(steer),
            UnitKey::Message(answer),
        ],
        "shut, the steer stands outside the fold"
    );
    assert_eq!(row_keys(&model, 1), [UnitKey::TurnFold(turn_id)]);

    toggle_turn(&model, turn_id);
    let opened = rows(&model);
    assert_eq!(
        opened.iter().map(|row| row.key).collect::<Vec<_>>(),
        [
            UnitKey::Message(asked),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(answer),
        ],
        "open, the fold's row holds its work, the steer it stood among included"
    );
    assert_eq!(
        row_keys(&model, 1),
        [
            UnitKey::TurnFold(turn_id),
            UnitKey::Group(built),
            UnitKey::Message(steer),
            UnitKey::Group(tested),
        ]
    );
    assert_eq!(opened[1].units(), 1..5);
    assert_eq!(opened[2].units(), 5..6);
    assert_ne!(
        opened[1].revision, folded[1].revision,
        "the fold's row is drawn again"
    );
    assert_eq!(opened[0], folded[0], "the Prompt's row has not moved");
    assert_ne!(
        keys_version(&model),
        version,
        "the steer's row went into the fold's"
    );

    toggle_turn(&model, turn_id);
    assert_eq!(rows(&model), folded, "shut again, it is as it was");
}

#[test]
fn an_open_turn_folds_row_takes_no_unit_past_its_own_work() {
    let mut session = settled_with_a_steer();
    // The steer is the Turn's last word before its answer: nothing the fold
    // disclosed follows it, so it stands outside the fold's row open or shut.
    session.transcript.swap(2, 3);
    let turn_id = session.turns[0].id;
    let model = open_on(&session);
    toggle_turn(&model, turn_id);
    let keys = rows(&model).iter().map(|row| row.key).collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            UnitKey::Message(session.messages[0].id),
            UnitKey::TurnFold(turn_id),
            UnitKey::Message(session.messages[1].id),
            UnitKey::Message(session.messages[2].id),
        ]
    );
    assert_eq!(
        rows(&model)[1].units().len(),
        2,
        "its marker and one Group of two commands"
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
    let model = open_on(&session);
    let collapsed = rows(&model);
    let version = keys_version(&model);
    assert_eq!(collapsed[1].key, UnitKey::Group(first.id()));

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
