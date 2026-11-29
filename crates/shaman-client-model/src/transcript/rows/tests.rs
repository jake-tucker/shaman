//! The rows a Transcript is drawn as, with no Server: a Session landed and
//! streamed into, and which rows there are, what each is keyed by and when
//! its revision moves read out.

use shaman_protocol::{
    Message, MessageId, MessageRole, MessageStatus, SessionChange, SessionRevision,
    SessionSnapshot, SessionUpdate, TranscriptItem, TurnId, TurnStatus,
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

#[test]
fn a_row_removed_moves_the_keys_version() {
    let mut session = streaming();
    session.turns[0].status = TurnStatus::Completed;
    session.turns[0].settled_at = Some(shaman_protocol::SessionTimestamp(2_000));
    session.messages[1].status = MessageStatus::Completed;
    // A settled Turn's work folds away behind its marker once it holds work
    // to fold: a command run before the answer.
    let command = shaman_protocol::Activity::Command {
        id: shaman_protocol::ActivityId::new(),
        turn_id: session.turns[0].id,
        status: shaman_protocol::ActivityStatus::Completed,
        command: "ls".to_owned(),
        cwd: None,
        output: "a\nb".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
    };
    session.transcript.insert(
        1,
        TranscriptItem::Activity {
            activity_id: command.id(),
        },
    );
    session.activities.push(command);
    let model = open_on(&session);
    let folded = rows(&model);
    let version = keys_version(&model);
    let marker = folded
        .iter()
        .find(|row| matches!(row.key, UnitKey::TurnFold(_)))
        .expect("the settled Turn stands folded")
        .key;

    let UnitKey::TurnFold(turn_id) = marker else {
        unreachable!()
    };
    model
        .view(model.open().reference().unwrap())
        .unwrap()
        .toggle_turn(turn_id);

    let opened = rows(&model);
    assert!(opened.len() > folded.len(), "{opened:?}");
    assert_ne!(keys_version(&model), version, "rows came between others");
}
