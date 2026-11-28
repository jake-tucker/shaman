//! What becomes of the Prompts a Client follows when their Server goes away:
//! a stop withdraws every Prompt still waiting, queued or steering, as
//! cancelled with no reason named (ADR 0029), and a crash may lose one storage
//! had not yet taken. The Client that wrote each gives it back to the composer
//! it was written in, in the order admitted, and sends none again by itself;
//! one another Client wrote is shown as its Session reports it. Headless: the
//! Server's loss, its answers and the Session's readings in, the drafts and
//! readings out.

use shaman_protocol::{
    AttachmentId, InitialPrompt, Outlook, PromptDelivery, PromptStatus, SessionChange, SessionId,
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
    apply(
        model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Recovering(recovering(1))),
            worktree_intended: false,
            moment: moment(),
        },
    );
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
            ClientTransition::AdmitPrompt { .. } | ClientTransition::CreateSession(_)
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

#[test]
fn what_lands_before_the_session_is_read_afresh_settles_nothing_of_a_stop() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (prompt, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);

    lose_local_server(&mut model);
    // An update the stopped Server sent, landing late.
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: prompt.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert!(model.drafts().is_empty(&key));

    let mut restored = as_restored(&held);
    restored.revision = shaman_protocol::SessionRevision(held.revision.0 + 2);
    land(&mut model, &restored);
    assert_eq!(model.drafts().text(&key), "Queued");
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

#[test]
fn a_replaced_server_gives_back_the_prompts_waiting_in_the_session_it_ends() {
    let session = working();
    let mut model = open_on(&session);
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(health(SessionId::new()))),
            worktree_intended: false,
            moment: moment(),
        },
    );
    let (_, held) = admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    admit(&mut model, &held, "Steering", PromptDelivery::Steer);

    let applied = apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(health(SessionId::new()))),
            worktree_intended: false,
            moment: moment(),
        },
    );

    assert!(applied.ended.is_some(), "the Session is left");
    assert_eq!(
        model.drafts().text(&DraftKey::Landing),
        "Queued",
        "the first comes home with the Session's draft"
    );
    assert_eq!(recalled(&mut model, DraftKey::Landing)[0], "Steering");
}

#[test]
fn a_replaced_server_leaves_a_draft_being_written_and_sets_its_prompts_in_history() {
    let session = working();
    let mut model = open_on(&session);
    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(health(SessionId::new()))),
            worktree_intended: false,
            moment: moment(),
        },
    );
    admit(&mut model, &session, "Queued", PromptDelivery::Queue);
    write(&mut model, "Half written");
    let before = handed_back(&model, &draft_key(&model, &session));

    apply(
        &mut model,
        ClientEvent::Lifecycle {
            event: Box::new(ManagedEvent::Connected(health(SessionId::new()))),
            worktree_intended: false,
            moment: moment(),
        },
    );

    assert_eq!(model.drafts().text(&DraftKey::Landing), "Half written");
    assert_eq!(handed_back(&model, &DraftKey::Landing), before + 1);
    assert_eq!(recalled(&mut model, DraftKey::Landing)[0], "Queued");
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
        crate::entrance::ReaderAct::OpenSession(reference),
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
        crate::entrance::ReaderAct::OpenSession(reference.clone()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    let (_, held) = admit(&mut model, &session, "Queued there", PromptDelivery::Queue);

    // The Local Server's loss is not the Remote's.
    lose_local_server(&mut model);
    let mut read_again = held.clone();
    read_again.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    land(&mut model, &read_again);
    assert!(
        model
            .drafts()
            .is_empty(&DraftKey::Session(reference.clone()))
    );

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    land(&mut model, &as_restored(&read_again));

    assert_eq!(
        model.drafts().text(&DraftKey::Session(reference)),
        "Queued there"
    );
    assert_ne!(Outlook::Local, studio());
}
