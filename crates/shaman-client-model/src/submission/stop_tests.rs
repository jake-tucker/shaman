//! What becomes of the Prompts a Client follows when their Server goes away:
//! a stop withdraws every Prompt still waiting, queued or steering, as
//! cancelled with no reason named (ADR 0029), and a crash may lose one storage
//! had not yet taken. The Client that wrote each gives it back to the composer
//! it was written in, in the order admitted, and sends none again by itself;
//! one another Client wrote is shown as its Session reports it. Headless: the
//! Server's loss, its answers and the Session's readings in, the drafts and
//! readings out.

use shaman_protocol::{
    AttachmentId, InitialPrompt, PromptDelivery, PromptStatus, SessionChange, SessionId,
    SessionSnapshot, TurnStatus,
};

use crate::{
    client::ClientModel,
    draft::DraftKey,
    entrance::{ClientEvent, ClientTransition},
    events::ManagedEvent,
    fixtures::{
        apply, catalog, health, holding, land, moment, open_on, recovering, settling, snapshot,
        studio, submit, turn, update, write,
    },
};

/// A Session whose Turn works, so a Prompt written now waits behind it.
fn working() -> SessionSnapshot {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    session
}

/// The reader writes `text` and submits it as `delivery`, and the Session
/// reports it waiting: answers the Prompt and the Session holding it.
fn admit(
    model: &mut ClientModel,
    session: &SessionSnapshot,
    text: &str,
    delivery: PromptDelivery,
) -> (InitialPrompt, SessionSnapshot) {
    write(model, text);
    let prompt = match submit(model, delivery).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    };
    let held = holding(session, &prompt, delivery, PromptStatus::Pending);
    land(model, &held);
    (prompt, held)
}

/// The Client's own Server stops answering, as its lifecycle stream says.
fn lose_local_server(model: &mut ClientModel) {
    crate::fixtures::lose_own_server(model);
}

/// The Client's own Server answers for the first time.
fn first_answer(model: &mut ClientModel) {
    crate::fixtures::own_server_answers(model, SessionId::new());
}

/// The Client's own Server is replaced, as the managed client tells it: it
/// is lost, and an instance not heard before answers.
fn connect_to_a_new_instance(model: &mut ClientModel) -> crate::entrance::Applied {
    crate::fixtures::replace_own_server(model)
}

/// `session` as the next Server reads it: idle, its Turn failed, and every
/// Prompt still waiting withdrawn as cancelled with no reason named.
fn as_restored(session: &SessionSnapshot) -> SessionSnapshot {
    let mut restored = session.clone();
    restored.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    restored.session.working_since = None;
    for turn in &mut restored.turns {
        turn.status = TurnStatus::Failed;
    }
    for prompt in &mut restored.prompts {
        if prompt.status == PromptStatus::Pending {
            prompt.status = PromptStatus::Cancelled;
        }
    }
    restored
}

fn draft_key(model: &ClientModel, session: &SessionSnapshot) -> DraftKey {
    DraftKey::Session(model.in_outlook(session.session.id))
}

/// How many times the model has handed `key`'s draft something back.
fn handed_back(model: &ClientModel, key: &DraftKey) -> u64 {
    model
        .drafts()
        .get(key)
        .map_or(0, |draft| draft.handed_back())
}

/// The texts `key`'s Prompt history recalls, newest first.
fn recalled(model: &mut ClientModel, key: DraftKey) -> Vec<String> {
    let draft = model.drafts_mut().draft_mut(key);
    let mut texts = Vec::new();
    while draft.recall_previous().is_some() {
        let text = draft.text().to_owned();
        if texts.last() == Some(&text) {
            break;
        }
        texts.push(text);
    }
    texts
}

#[test]
fn queued_prompts_a_stopped_server_withdrew_come_back_in_the_order_admitted() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "First queued", PromptDelivery::Queue);
    let (_, held) = admit(&mut model, &held, "Second queued", PromptDelivery::Queue);
    assert!(model.drafts().is_empty(&key));

    lose_local_server(&mut model);
    let applied = land(&mut model, &as_restored(&held));

    assert_eq!(
        model.drafts().text(&key),
        "First queued",
        "the first admitted fills the empty composer"
    );
    assert!(
        !matches!(
            applied.transition,
            ClientTransition::AdmitPrompt { .. } | ClientTransition::CreateSession { .. }
        ),
        "none is sent again by itself: {:?}",
        applied.transition
    );
    assert!(model.queued_prompts(session.session.id).is_empty());
    assert_eq!(
        recalled(&mut model, key.clone())[0],
        "Second queued",
        "the next waits in the composer's history"
    );
}

#[test]
fn prompts_a_stopped_server_withdrew_wait_in_history_behind_a_draft_being_written() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    let (_, held) = admit(&mut model, &held, "Steering", PromptDelivery::Steer);
    write(&mut model, "Half written");
    let before = handed_back(&model, &key);

    lose_local_server(&mut model);
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Half written");
    assert_eq!(
        handed_back(&model, &key),
        before + 2,
        "both are handed back"
    );
    assert_eq!(
        recalled(&mut model, key)[..2],
        ["Steering".to_owned(), "Queued".to_owned()],
        "set in the history in the order admitted, the latest nearest"
    );
}

#[test]
fn a_pending_prompt_the_new_server_does_not_hold_comes_back_the_same_way() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Lost queued", PromptDelivery::Queue);
    let (_, held) = admit(&mut model, &held, "Lost steer", PromptDelivery::Steer);

    // A crash at the moment of admission: storage held neither.
    lose_local_server(&mut model);
    let mut restored = as_restored(&held);
    restored.prompts.clear();
    land(&mut model, &restored);

    assert_eq!(model.drafts().text(&key), "Lost queued");
    assert_eq!(recalled(&mut model, key)[0], "Lost steer");
    assert!(
        model.pending_prompts(session.session.id).is_empty(),
        "a steer given back is no longer drawn as on its way"
    );
}

#[test]
fn a_queued_prompt_another_client_wrote_shows_as_the_server_reports_it() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let theirs = InitialPrompt {
        id: shaman_protocol::PromptId::new(),
        text: "Written elsewhere".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    };
    let held = holding(
        &session,
        &theirs,
        PromptDelivery::Queue,
        PromptStatus::Pending,
    );
    land(&mut model, &held);
    assert_eq!(model.queued_prompts(session.session.id).len(), 1);

    lose_local_server(&mut model);
    land(&mut model, &as_restored(&held));

    assert!(model.drafts().is_empty(&key), "it was not this Client's");
    assert!(model.queued_prompts(session.session.id).is_empty());
}

#[test]
fn a_queued_prompt_of_its_own_cancelled_while_its_server_stood_is_not_given_back() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Never mind", PromptDelivery::Queue);

    // Its card's cross, in this Client or another: a reader asked.
    land(&mut model, &settling(&held, 0, PromptStatus::Cancelled));

    assert!(model.drafts().is_empty(&key));
    assert!(model.queued_prompts(session.session.id).is_empty());
}

#[test]
fn a_prompt_still_waiting_after_the_stop_is_shown_as_reported_and_followed_on() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Still queued", PromptDelivery::Queue);

    // A Server that did not withdraw it — one that never stopped, or one
    // of a Remote that has not taken this change — still holds it waiting.
    lose_local_server(&mut model);
    let mut read_again = held.clone();
    read_again.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    land(&mut model, &read_again);
    assert!(model.drafts().is_empty(&key));
    assert_eq!(model.queued_prompts(session.session.id).len(), 1);

    // Cancelled afterwards by its cross, it was asked for, and is not owed.
    land(
        &mut model,
        &settling(&read_again, 0, PromptStatus::Cancelled),
    );
    assert!(model.drafts().is_empty(&key));
}

/// The open Session's stream is its own: a catalog or lifecycle stream may
/// drop and answer again while it stays up, and what it goes on saying
/// settles a Prompt this Client follows as it always did.
#[test]
fn an_update_after_a_loss_still_lets_a_steer_its_turn_took_go() {
    let session = working();
    let mut model = open_on(&session);
    let (steer, held) = admit(&mut model, &session, "Steering", PromptDelivery::Steer);
    assert_eq!(model.pending_prompts(session.session.id).len(), 1);

    lose_local_server(&mut model);
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: steer.id,
            status: PromptStatus::Delivered,
        }],
    );

    assert!(
        model.pending_prompts(session.session.id).is_empty(),
        "a delivered steer is not drawn as on its way under its own Message"
    );
}

#[test]
fn an_update_after_a_loss_still_gives_back_a_steer_a_compaction_left_unfinished() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (steer, held) = admit(
        &mut model,
        &session,
        "After the compaction",
        PromptDelivery::Steer,
    );

    lose_local_server(&mut model);
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptWithdrawn {
            prompt_id: steer.id,
            withdrawal: shaman_protocol::PromptWithdrawal::CompactionUnfinished {
                turn_id: held.turns[0].id,
            },
        }],
    );

    assert_eq!(model.drafts().text(&key), "After the compaction");
}

/// A plain cancel an update reports was asked for by a reader: a stop's
/// withdrawals reach a Client only in a fresh reading of the next Server.
#[test]
fn a_readers_own_cancel_after_a_loss_is_not_given_back_then_or_at_the_next_reading() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (prompt, held) = admit(&mut model, &session, "Never mind", PromptDelivery::Queue);

    lose_local_server(&mut model);
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: prompt.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert!(model.drafts().is_empty(&key));

    let mut read_again = settling(&held, held.prompts.len() - 1, PromptStatus::Cancelled);
    read_again.revision = shaman_protocol::SessionRevision(held.revision.0 + 2);
    land(&mut model, &read_again);
    assert!(
        model.drafts().is_empty(&key),
        "nor when the Session is read again"
    );
}

/// Return on an idle Session, then an interrupt this Client confirmed, and the
/// Server goes before the cancel lands: the Prompt is owed back twice over,
/// to its writer and to its interrupter, and comes back once.
fn interrupted_before_the_stop() -> (ClientModel, SessionSnapshot, DraftKey) {
    let mut session = snapshot();
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Go", PromptDelivery::Steer);
    let moment = moment();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::RequestInterrupt(moment),
    );
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::ConfirmInterrupt(moment),
    );
    (model, held, key)
}

#[test]
fn a_prompt_interrupted_and_lost_to_a_crash_comes_back_once() {
    let (mut model, held, key) = interrupted_before_the_stop();
    let before = handed_back(&model, &key);

    lose_local_server(&mut model);
    let mut restored = as_restored(&held);
    restored.prompts.clear();
    land(&mut model, &restored);

    assert_eq!(model.drafts().text(&key), "Go");
    assert_eq!(handed_back(&model, &key), before + 1, "once, not twice");
}

#[test]
fn a_prompt_interrupted_and_withdrawn_at_a_stop_comes_back_once() {
    let (mut model, held, key) = interrupted_before_the_stop();
    let before = handed_back(&model, &key);

    lose_local_server(&mut model);
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Go");
    assert_eq!(handed_back(&model, &key), before + 1, "once, not twice");
}

#[test]
fn a_prompt_interrupted_and_lost_to_a_replacement_comes_back_once() {
    let (mut model, held, key) = interrupted_before_the_stop();
    first_answer(&mut model);
    let before = handed_back(&model, &key);

    connect_to_a_new_instance(&mut model);
    let mut restored = as_restored(&held);
    restored.prompts.clear();
    land(&mut model, &restored);

    assert_eq!(model.drafts().text(&key), "Go");
    assert_eq!(handed_back(&model, &key), before + 1, "once, not twice");
}

/// The Prompt that began a Session is this Client's as much as any it sent
/// there, and a stop before its Turn was stored withdraws it.
#[test]
fn a_sessions_first_prompt_a_stop_withdrew_comes_back_to_its_composer() {
    let mut model = crate::fixtures::model();
    write(&mut model, "Begin here");
    let request = match submit(&mut model, PromptDelivery::Steer).transition {
        ClientTransition::CreateSession { request, .. } => request,
        other => panic!("expected a creation, got {other:?}"),
    };
    let made = holding(
        &snapshot(),
        &request.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    land(&mut model, &made);
    let key = draft_key(&model, &made);
    assert!(model.drafts().is_empty(&key));
    assert_eq!(
        model.pending_prompts(made.session.id).len(),
        1,
        "drawn once, from this Client's hand and the Session's alike"
    );

    lose_local_server(&mut model);
    land(&mut model, &as_restored(&made));

    assert_eq!(model.drafts().text(&key), "Begin here");
    assert!(model.pending_prompts(made.session.id).is_empty());
}

#[test]
fn a_prompt_given_back_after_a_stop_keeps_the_attachment_it_binds() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let image = AttachmentId::new("picture");
    write(&mut model, "Look at ");
    {
        let draft = model.drafts_mut().draft_mut(key.clone());
        let end = draft.text().len();
        draft
            .insert_attachment(end..end, image.clone())
            .expect("the end is a span");
    }
    let prompt = match submit(&mut model, PromptDelivery::Queue).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    };
    assert_eq!(prompt.attachments.len(), 1);
    let held = holding(
        &session,
        &prompt,
        PromptDelivery::Queue,
        PromptStatus::Pending,
    );
    land(&mut model, &held);

    lose_local_server(&mut model);
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), prompt.text);
    assert_eq!(model.drafts().bound_attachments(&key), vec![image]);
}

/// A replaced Server leaves the reader in the open Session, which its stream
/// reads afresh from the new one: the Prompts this Client followed waiting
/// there come back by that reading, as after any stop, and not before it.
#[test]
fn a_replaced_server_gives_back_the_prompts_the_new_one_withdrew_as_the_session_is_read_afresh() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    first_answer(&mut model);
    let (_, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    let (_, held) = admit(&mut model, &held, "Steering", PromptDelivery::Steer);

    let applied = connect_to_a_new_instance(&mut model);
    assert!(applied.ended.is_none(), "the Session is not left");
    assert!(
        model.drafts().is_empty(&key),
        "nothing is given back before the new Server is read"
    );

    land(&mut model, &as_restored(&held));

    assert_eq!(
        model.drafts().text(&key),
        "Queued",
        "the first admitted fills the empty composer"
    );
    assert_eq!(recalled(&mut model, key)[0], "Steering");
}

/// A steer its Turn refused, left waiting to begin the next Turn (ADR-0087),
/// is withdrawn with the rest by the Server that replaced its own, and comes
/// back to its writer once, by the fresh reading.
#[test]
fn a_refused_steer_left_waiting_at_a_replacement_comes_back_once() {
    let session = working();
    let refused_by = session.turns[0].id;
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    first_answer(&mut model);
    let (_, mut held) = admit(&mut model, &session, "Refused steer", PromptDelivery::Steer);
    held.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    held.prompts[0].refused_in = Some(refused_by);
    land(&mut model, &held);
    assert!(
        model.drafts().is_empty(&key),
        "still waiting, to begin the next Turn"
    );
    let before = handed_back(&model, &key);

    connect_to_a_new_instance(&mut model);
    land(&mut model, &as_restored(&held));
    let mut later = as_restored(&held);
    later.revision = shaman_protocol::SessionRevision(later.revision.0 + 2);
    land(&mut model, &later);

    assert_eq!(model.drafts().text(&key), "Refused steer");
    assert_eq!(handed_back(&model, &key), before + 1, "once");
}

#[test]
fn a_replaced_server_leaves_a_draft_being_written_and_sets_its_prompts_in_history() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    first_answer(&mut model);
    let (_, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    write(&mut model, "Half written");
    let before = handed_back(&model, &key);

    connect_to_a_new_instance(&mut model);
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Half written");
    assert_eq!(handed_back(&model, &key), before + 1);
    assert_eq!(recalled(&mut model, key)[0], "Queued");
}

/// A steer its Turn took in the last instant before the stop was delivered,
/// which the new Server's reading says: it is not given back as well.
#[test]
fn a_prompt_delivered_just_before_a_replacement_is_not_given_back() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    first_answer(&mut model);
    let (_, held) = admit(&mut model, &session, "Taken", PromptDelivery::Steer);
    let before = handed_back(&model, &key);

    connect_to_a_new_instance(&mut model);
    let mut restored = as_restored(&held);
    for prompt in &mut restored.prompts {
        prompt.status = PromptStatus::Delivered;
    }
    land(&mut model, &restored);

    assert!(
        model.drafts().is_empty(&key),
        "delivered, so not given back"
    );
    assert_eq!(handed_back(&model, &key), before);
}

/// The new Server keeps the first Prompt of a Session whose Worktree
/// preparation can still be rejoined, to deliver as that preparation is: it
/// is shown waiting as the Session reports it, and not given back.
#[test]
fn a_first_prompt_the_new_server_keeps_to_deliver_is_not_given_back() {
    let mut model = crate::fixtures::model();
    first_answer(&mut model);
    write(&mut model, "Begin here");
    let request = match submit(&mut model, PromptDelivery::Steer).transition {
        ClientTransition::CreateSession { request, .. } => request,
        other => panic!("expected a creation, got {other:?}"),
    };
    let made = holding(
        &snapshot(),
        &request.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    let key = draft_key(&model, &made);

    connect_to_a_new_instance(&mut model);
    let mut kept = made.clone();
    kept.revision = shaman_protocol::SessionRevision(made.revision.0 + 1);
    land(&mut model, &kept);

    assert!(
        model.drafts().is_empty(&key),
        "kept to deliver, not given back"
    );
    assert_eq!(
        model.pending_prompts(made.session.id).len(),
        1,
        "still drawn waiting, as the Session reports it"
    );
}

#[test]
fn a_session_left_before_its_server_stopped_gives_its_prompts_back_when_next_read() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    crate::fixtures::open_landing(&mut model);

    lose_local_server(&mut model);
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(as_restored(&held)),
            moment: moment(),
        },
    );

    assert_eq!(model.drafts().text(&key), "Queued");
}

#[test]
fn a_remote_that_stopped_gives_back_what_it_withdrew_to_the_client_that_stayed() {
    let mut model = crate::fixtures::model();
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio()),
    );
    let session = working();
    let reference = model.in_outlook(session.session.id);
    assert_eq!(reference.origin, studio());
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    let key = DraftKey::Session(reference);
    let (_, held) = admit(
        &mut model,
        &session,
        "Cancelled there",
        PromptDelivery::Queue,
    );
    let (_, held) = admit(&mut model, &held, "Queued there", PromptDelivery::Queue);

    // The local Server's loss is not the Remote's: a fresh reading of the
    // Remote's Session finding the first cancelled says a reader cancelled it.
    lose_local_server(&mut model);
    let mut read_again = settling(&held, 0, PromptStatus::Cancelled);
    read_again.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    land(&mut model, &read_again);
    assert!(model.drafts().is_empty(&key));

    let before = handed_back(&model, &key);
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    land(&mut model, &as_restored(&read_again));

    assert_eq!(model.drafts().text(&key), "Queued there");
    assert_eq!(
        handed_back(&model, &key),
        before + 1,
        "the first is not given back"
    );
}

/// A Prompt still on its way when the loss is heard of, which the next Server
/// stored and withdrew: found admitted and withdrawn in the same reading, it
/// is this Client's own to give back like any it followed already.
#[test]
fn a_prompt_on_its_way_at_the_loss_and_withdrawn_comes_back() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    write(&mut model, "Racing the stop");
    let prompt = match submit(&mut model, PromptDelivery::Queue).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    };

    lose_local_server(&mut model);
    let held = holding(
        &session,
        &prompt,
        PromptDelivery::Queue,
        PromptStatus::Pending,
    );
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Racing the stop");
}

/// The same Prompt refused on its way, its text restored to the composer, and
/// found stored and withdrawn by the next Server: finding it admitted after
/// all takes the restored text away, and its withdrawal gives it back.
#[test]
fn a_prompt_refused_at_the_loss_and_withdrawn_stays_in_the_composer() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    write(&mut model, "Racing the stop");
    let prompt = match submit(&mut model, PromptDelivery::Queue).transition {
        ClientTransition::AdmitPrompt { request, .. } => request.prompt,
        other => panic!("expected an admission, got {other:?}"),
    };
    let reference = model.in_outlook(session.session.id);
    apply(
        &mut model,
        ClientEvent::PromptAdmissionFailed {
            session: reference,
            prompt_id: prompt.id,
            error: "the server went away".to_owned(),
        },
    );
    assert_eq!(model.drafts().text(&key), "Racing the stop");

    lose_local_server(&mut model);
    let held = holding(
        &session,
        &prompt,
        PromptDelivery::Queue,
        PromptStatus::Pending,
    );
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Racing the stop");
}

/// An interrupt the reader confirms while the Server does not answer, and a
/// next Server that does not hold the Prompt it would have withdrawn: the
/// withdrawal never lands, and the Prompt comes back once all the same.
#[test]
fn a_prompt_interrupted_during_the_outage_and_lost_comes_back_once() {
    let mut session = snapshot();
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1));
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Go", PromptDelivery::Steer);
    let before = handed_back(&model, &key);

    lose_local_server(&mut model);
    let moment = moment();
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::RequestInterrupt(moment),
    );
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::ConfirmInterrupt(moment),
    );
    let mut restored = as_restored(&held);
    restored.prompts.clear();
    land(&mut model, &restored);

    assert_eq!(model.drafts().text(&key), "Go");
    assert_eq!(handed_back(&model, &key), before + 1, "once, not twice");
}

/// Turning the Outlook away and back is leaving the Session as going to the
/// Landing is: what this Client followed there settles when it is next read.
#[test]
fn a_remote_session_left_by_turning_the_outlook_gives_its_prompts_back_when_next_read() {
    let mut model = crate::fixtures::model();
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio()),
    );
    let session = working();
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    let (_, held) = admit(&mut model, &session, "Queued there", PromptDelivery::Queue);

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(shaman_protocol::Outlook::Local),
    );
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::TurnOutlook(studio()),
    );
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    crate::fixtures::act(
        &mut model,
        crate::entrance::ReaderAct::OpenSession(reference.clone(), crate::fixtures::moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(as_restored(&held)),
            moment: moment(),
        },
    );

    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference)),
        "Queued there"
    );
}

/// The reader turns to `outlook`.
fn turn_to(model: &mut ClientModel, outlook: shaman_protocol::Outlook) {
    crate::fixtures::act(model, crate::entrance::ReaderAct::TurnOutlook(outlook));
}

/// The reader opens `session` where the Outlook is turned, and it attaches
/// as `read`.
fn open_as(model: &mut ClientModel, session: &SessionSnapshot, read: &SessionSnapshot) {
    let reference = model.in_outlook(session.session.id);
    crate::fixtures::act(
        model,
        crate::entrance::ReaderAct::OpenSession(reference, crate::fixtures::moment()),
    );
    apply(
        model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(read.clone()),
            moment: moment(),
        },
    );
}

/// A model turned toward `studio` with `session` open there.
fn open_on_studio(session: &SessionSnapshot) -> ClientModel {
    let mut model = crate::fixtures::model();
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    turn_to(&mut model, studio());
    open_as(&mut model, session, session);
    model
}

/// Nothing follows a Remote's catalog while the Outlook is turned away from
/// it, outside Everywhere, so its Server may stop and start again unheard:
/// the next fresh reading of its Session judges what this Client holds there
/// as after a loss.
#[test]
fn a_remote_that_stops_unheard_while_the_outlook_is_turned_away_gives_back_when_next_read() {
    let session = working();
    let mut model = open_on_studio(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Queued there", PromptDelivery::Queue);

    turn_to(&mut model, shaman_protocol::Outlook::Local);
    turn_to(&mut model, studio());
    open_as(&mut model, &session, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Queued there");
}

/// Everywhere follows every Remote's catalog throughout, so turning away
/// from one stops nothing being heard, and its own stream says whether it
/// went away.
#[test]
fn under_everywhere_a_remote_turned_away_from_is_judged_by_its_own_stream() {
    let session = working();
    let mut model = open_on_studio(&session);
    let sidebar = model.sidebar_mut();
    sidebar.choose_scope(crate::sidebar::SidebarListingScope::Everywhere);
    sidebar.ask_for_sessions();
    let discovery = sidebar
        .take_everywhere_remote_request()
        .expect("Everywhere asks for the paired Remotes first");
    sidebar
        .load_everywhere_remotes(
            discovery,
            vec![shaman_protocol::Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: "fingerprint".to_owned(),
                ways: Vec::new(),
                status: shaman_protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            }],
        )
        .expect("the answer is the one awaited");
    let key = draft_key(&model, &session);
    let (_, held) = admit(
        &mut model,
        &session,
        "Cancelled there",
        PromptDelivery::Queue,
    );

    turn_to(&mut model, shaman_protocol::Outlook::Local);
    turn_to(&mut model, studio());
    let mut read_again = settling(&held, held.prompts.len() - 1, PromptStatus::Cancelled);
    read_again.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    open_as(&mut model, &session, &read_again);

    assert!(
        model.drafts().is_empty(&key),
        "nothing went unheard, so a reader cancelled it"
    );
}

/// The lifecycle stream drops and the very instance last heard answers again
/// while the Session's own stream stays up: nothing stopped, and a cancel the
/// Session reports later was a reader's.
#[test]
fn the_same_instance_answering_again_forgets_the_loss() {
    let session = working();
    let mut model = crate::fixtures::model();
    let instance = SessionId::new();
    let connect = |model: &mut ClientModel| {
        apply(
            model,
            ClientEvent::Lifecycle {
                event: Box::new(ManagedEvent::Connected(health(instance))),
                moment: moment(),
            },
        );
    };
    connect(&mut model);
    open_as(&mut model, &session, &session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Never mind", PromptDelivery::Queue);

    lose_local_server(&mut model);
    connect(&mut model);
    crate::fixtures::open_landing(&mut model);
    let mut read_again = settling(&held, held.prompts.len() - 1, PromptStatus::Cancelled);
    read_again.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    open_as(&mut model, &session, &read_again);

    assert!(model.drafts().is_empty(&key));
}

/// A Session made after a loss was made by the Server answering since: a
/// creation the reader walked away from is read as fresh as its answer, so
/// another Client's interrupt of its first Prompt is that Client's to get
/// back, not its writer's too.
#[test]
fn a_session_created_detached_after_a_loss_is_judged_from_its_creation() {
    let mut model = crate::fixtures::model();
    lose_local_server(&mut model);
    write(&mut model, "Begin");
    let request = match submit(&mut model, PromptDelivery::Steer).transition {
        ClientTransition::CreateSession { request, .. } => request,
        other => panic!("expected a creation, got {other:?}"),
    };
    crate::fixtures::open_landing(&mut model);
    let made = holding(
        &snapshot(),
        &request.prompt,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    let applied = apply(
        &mut model,
        ClientEvent::SessionCreated {
            snapshot: Box::new(made.clone()),
            moment: moment(),
        },
    );
    assert!(applied.detached);
    let key = draft_key(&model, &made);
    let before = handed_back(&model, &key);

    open_as(
        &mut model,
        &made,
        &settling(&made, 0, PromptStatus::Cancelled),
    );

    assert_eq!(handed_back(&model, &key), before, "not given back");
}

#[test]
fn a_pairing_that_ends_forgets_what_was_held_waiting_there() {
    let session = working();
    let mut model = open_on_studio(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Queued there", PromptDelivery::Queue);
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );

    apply(&mut model, ClientEvent::PairingEnded(studio()));
    open_as(&mut model, &session, &as_restored(&held));

    assert!(model.drafts().is_empty(&key), "nothing held there is left");
}

/// The Client's own Server replaced with a Remote's Session open: the reader
/// stays in it, and its Server was not the one replaced, so what is followed
/// there is kept to settle when it is next read after that Remote's own loss.
#[test]
fn a_replaced_local_server_keeps_what_is_followed_in_a_remotes_open_session() {
    let session = working();
    let mut model = open_on_studio(&session);
    let key = draft_key(&model, &session);
    first_answer(&mut model);
    let (_, held) = admit(&mut model, &session, "Queued there", PromptDelivery::Queue);

    let applied = connect_to_a_new_instance(&mut model);
    assert!(applied.ended.is_none(), "the Session is not left");
    assert!(
        model.drafts().is_empty(&key),
        "nothing of the Remote's is given back for the local Server's sake"
    );

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Queued there");
}

#[test]
fn a_second_loss_before_the_first_reading_gives_back_once() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (_, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    let before = handed_back(&model, &key);

    lose_local_server(&mut model);
    lose_local_server(&mut model);
    land(&mut model, &as_restored(&held));

    assert_eq!(model.drafts().text(&key), "Queued");
    assert_eq!(handed_back(&model, &key), before + 1);
}

/// Reading one Session afresh says nothing of another of the same Server:
/// each is judged by its own first reading since the loss.
#[test]
fn two_sessions_of_one_server_read_at_different_times_each_give_back_their_own() {
    let first = working();
    let mut second = working();
    second.session.id = SessionId::new();
    let mut model = open_on(&first);
    let (_, first_held) = admit(&mut model, &first, "In the first", PromptDelivery::Queue);
    open_as(&mut model, &second, &second);
    let (_, second_held) = admit(&mut model, &second, "In the second", PromptDelivery::Queue);

    lose_local_server(&mut model);
    open_as(&mut model, &first, &as_restored(&first_held));
    assert_eq!(
        model.drafts().text(&draft_key(&model, &first)),
        "In the first"
    );

    open_as(&mut model, &second, &as_restored(&second_held));
    assert_eq!(
        model.drafts().text(&draft_key(&model, &second)),
        "In the second"
    );
}
