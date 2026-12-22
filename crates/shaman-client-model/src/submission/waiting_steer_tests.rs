//! What a Client draws and gives back of a steer its Provider has not taken
//! when the Turn it was to steer settles (ADR 0087). One its Provider refused
//! leaves the Transcript's foot for the head of the queue, where its writer
//! may take it back; one the Session withdraws because its Turn failed or was
//! interrupted first goes back to the composer of the Client that wrote it,
//! the Prompt saying why, as one a Compaction left unfinished does. A Client
//! that does not know the reason shows it cancelled and gives nothing back.
//! Headless: the Session's updates in, the readings, drafts and asks out.

use shaman_protocol::{
    InitialPrompt, PromptDelivery, PromptStatus, PromptWithdrawal, SessionChange, SessionSnapshot,
    TurnStatus,
};

use crate::{
    client::ClientModel,
    draft::DraftKey,
    entrance::{ClientTransition, ReaderAct},
    fixtures::{act, holding, land, open_on, snapshot, submit, turn, update, write},
    keys::ComposerMode,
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

/// `session` a revision on, as `changes` leave it.
fn landed(session: &SessionSnapshot, changes: &[SessionChange]) -> SessionSnapshot {
    let mut next = session.clone();
    next.revision = shaman_protocol::SessionRevision(session.revision.0 + 1);
    for change in changes {
        match change {
            SessionChange::PromptRefused { prompt_id, turn_id } => {
                let prompt = next
                    .prompts
                    .iter_mut()
                    .find(|prompt| prompt.id == *prompt_id)
                    .expect("the Session holds the refused Prompt");
                prompt.refused_in = Some(*turn_id);
            }
            SessionChange::TurnStatusChanged {
                turn_id, status, ..
            } => {
                let turn = next
                    .turns
                    .iter_mut()
                    .find(|turn| turn.id == *turn_id)
                    .expect("the Session holds the Turn");
                turn.status = *status;
            }
            other => panic!("the fixture lands no {other:?}"),
        }
    }
    next
}

/// `session`'s Provider refuses `steer` as a steer of its working Turn:
/// the change lands as its stream sends it, and answers the Session so.
fn refuse(
    model: &mut ClientModel,
    session: &SessionSnapshot,
    steer: &InitialPrompt,
) -> SessionSnapshot {
    let changes = vec![SessionChange::PromptRefused {
        prompt_id: steer.id,
        turn_id: session.turns[0].id,
    }];
    update(model, session, changes.clone());
    landed(session, &changes)
}

fn draft_key(model: &ClientModel, session: &SessionSnapshot) -> DraftKey {
    DraftKey::Session(model.on_landing_origin(session.session.id))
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
fn a_steer_its_provider_refused_leaves_the_transcripts_foot_for_the_head_of_the_queue() {
    let session = working();
    let mut model = open_on(&session);
    let (queued, held) = admit(&mut model, &session, "Queued first", PromptDelivery::Queue);
    let (steer, held) = admit(&mut model, &held, "Steer refused", PromptDelivery::Steer);
    assert_eq!(
        model.pending_prompts(session.session.id).len(),
        1,
        "a steer just sent stands at the Transcript's foot"
    );

    refuse(&mut model, &held, &steer);

    assert!(
        model.pending_prompts(session.session.id).is_empty(),
        "a refused steer is no Message of the working Turn"
    );
    let listed = model
        .queued_prompts(session.session.id)
        .iter()
        .map(|prompt| (prompt.id, prompt.refused))
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        vec![(steer.id, true), (queued.id, false)],
        "the refused steer leads the queue, ahead of every queued Prompt"
    );
}

#[test]
fn a_refused_steer_is_taken_back_from_the_queue_and_never_promoted() {
    let session = working();
    let mut model = open_on(&session);
    let (steer, held) = admit(&mut model, &session, "Steer refused", PromptDelivery::Steer);
    refuse(&mut model, &held, &steer);

    act(&mut model, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts { selected: steer.id }
    );
    assert_eq!(
        act(&mut model, ReaderAct::PromoteSelectedPrompt).transition,
        ClientTransition::Continue,
        "a refused steer steers already, so a promotion asks nothing"
    );

    act(&mut model, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        act(&mut model, ReaderAct::CancelSelectedPrompt).transition,
        ClientTransition::CancelPrompt {
            session: model.on_landing_origin(session.session.id),
            prompt_id: steer.id,
        },
        "its writer takes it back as a queued Prompt is taken back"
    );
}

#[test]
fn a_refused_steer_whose_turn_completed_stands_at_the_foot_again_on_its_way_to_the_next_turn() {
    let session = working();
    let mut model = open_on(&session);
    let (steer, held) = admit(&mut model, &session, "Steer refused", PromptDelivery::Steer);
    let held = refuse(&mut model, &held, &steer);

    update(
        &mut model,
        &held,
        vec![SessionChange::TurnStatusChanged {
            turn_id: held.turns[0].id,
            status: TurnStatus::Completed,
            settled_at: None,
        }],
    );

    assert!(model.queued_prompts(session.session.id).is_empty());
    assert_eq!(
        model
            .pending_prompts(session.session.id)
            .iter()
            .map(|pending| pending.prompt.id)
            .collect::<Vec<_>>(),
        vec![steer.id],
        "the steer that begins the next Turn is drawn as the Message it will be"
    );
}

#[test]
fn a_steer_withdrawn_because_its_turn_ended_first_goes_back_to_its_writer() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (steer, held) = admit(&mut model, &session, "Change course", PromptDelivery::Steer);

    update(
        &mut model,
        &held,
        vec![SessionChange::PromptWithdrawn {
            prompt_id: steer.id,
            withdrawal: PromptWithdrawal::TurnEndedFirst {
                turn_id: held.turns[0].id,
            },
        }],
    );

    assert_eq!(model.drafts().text(&key), "Change course");
    assert!(model.pending_prompts(session.session.id).is_empty());
    assert!(model.queued_prompts(session.session.id).is_empty());
}

#[test]
fn steers_withdrawn_together_come_back_in_the_order_written_into_the_draft_then_the_history() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (first, held) = admit(&mut model, &session, "First steer", PromptDelivery::Steer);
    let (second, held) = admit(&mut model, &held, "Second steer", PromptDelivery::Steer);
    let turn_id = held.turns[0].id;

    update(
        &mut model,
        &held,
        vec![
            SessionChange::PromptWithdrawn {
                prompt_id: first.id,
                withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
            },
            SessionChange::PromptWithdrawn {
                prompt_id: second.id,
                withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
            },
            SessionChange::TurnStatusChanged {
                turn_id,
                status: TurnStatus::Interrupted,
                settled_at: None,
            },
        ],
    );

    assert_eq!(
        model.drafts().text(&key),
        "First steer",
        "the first written takes the empty draft"
    );
    assert!(
        recalled(&mut model, key).contains(&"Second steer".to_owned()),
        "the next waits in the Prompt history"
    );
}

#[test]
fn a_steer_another_client_wrote_is_shown_withdrawn_and_given_back_to_no_one_here() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let elsewhere = InitialPrompt {
        id: shaman_protocol::PromptId::new(),
        text: "Written on another Client".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    };
    let held = holding(
        &session,
        &elsewhere,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    land(&mut model, &held);

    update(
        &mut model,
        &held,
        vec![SessionChange::PromptWithdrawn {
            prompt_id: elsewhere.id,
            withdrawal: PromptWithdrawal::TurnEndedFirst {
                turn_id: held.turns[0].id,
            },
        }],
    );

    assert!(model.drafts().is_empty(&key));
    assert!(model.pending_prompts(session.session.id).is_empty());
}

/// A Client older than the reason reads it as one it does not know, which
/// its fallback holds (the Pairing wire's fallbacks read every such kind):
/// it shows the Prompt cancelled and gives nothing back.
#[test]
fn a_withdrawal_for_a_reason_the_client_does_not_know_shows_the_prompt_cancelled_and_gives_nothing_back()
 {
    let unknown = PromptWithdrawal::Unknown;
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (steer, held) = admit(&mut model, &session, "Change course", PromptDelivery::Steer);

    update(
        &mut model,
        &held,
        vec![SessionChange::PromptWithdrawn {
            prompt_id: steer.id,
            withdrawal: unknown,
        }],
    );

    assert!(model.drafts().is_empty(&key), "nothing is given back");
    assert!(model.pending_prompts(session.session.id).is_empty());
    let shown = model
        .open()
        .snapshot()
        .and_then(|snapshot| snapshot.prompts.iter().find(|prompt| prompt.id == steer.id))
        .map(|prompt| prompt.status);
    assert_eq!(shown, Some(PromptStatus::Cancelled));
}

/// A Session a completed Turn left owed the next Turn's start by a steer
/// still waiting: Working, with no Turn at work.
fn owed_by_a_carried_steer() -> SessionSnapshot {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Completed)];
    session.session.working_since = Some(shaman_protocol::SessionTimestamp(1_000));
    session
}

/// The reader interrupts the open Session, confirming it.
fn interrupt(model: &mut ClientModel) -> ClientTransition {
    let moment = crate::fixtures::moment();
    act(model, ReaderAct::RequestInterrupt(moment));
    act(model, ReaderAct::ConfirmInterrupt(moment)).transition
}

/// How many times the model has handed `key`'s draft something back.
fn handed_back(model: &ClientModel, key: &DraftKey) -> u64 {
    model
        .drafts()
        .get(key)
        .map_or(0, |draft| draft.handed_back())
}

#[test]
fn the_writer_who_interrupts_the_turn_its_carried_steer_was_owed_has_it_back_once() {
    let session = owed_by_a_carried_steer();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (steer, held) = admit(&mut model, &session, "Change course", PromptDelivery::Steer);
    assert!(matches!(
        interrupt(&mut model),
        ClientTransition::InterruptSession { .. }
    ));
    let before = handed_back(&model, &key);

    update(
        &mut model,
        &held,
        vec![SessionChange::PromptWithdrawn {
            prompt_id: steer.id,
            withdrawal: PromptWithdrawal::TurnEndedFirst {
                turn_id: held.turns[0].id,
            },
        }],
    );

    assert_eq!(model.drafts().text(&key), "Change course");
    assert_eq!(handed_back(&model, &key), before + 1, "once, not twice");
}

#[test]
fn an_interrupter_who_did_not_write_the_carried_steer_is_handed_nothing() {
    let session = owed_by_a_carried_steer();
    let elsewhere = InitialPrompt {
        id: shaman_protocol::PromptId::new(),
        text: "Written on another Client".to_owned(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    };
    let held = holding(
        &session,
        &elsewhere,
        PromptDelivery::Steer,
        PromptStatus::Pending,
    );
    let mut model = open_on(&held);
    let key = draft_key(&model, &held);
    assert!(matches!(
        interrupt(&mut model),
        ClientTransition::InterruptSession { .. }
    ));

    update(
        &mut model,
        &held,
        vec![SessionChange::PromptWithdrawn {
            prompt_id: elsewhere.id,
            withdrawal: PromptWithdrawal::TurnEndedFirst {
                turn_id: held.turns[0].id,
            },
        }],
    );

    assert!(
        model.drafts().is_empty(&key),
        "a steer no Turn took is its writer's, not the interrupter's"
    );
}

#[test]
fn a_steer_withdrawn_because_its_turn_failed_or_was_stopped_says_so_once_on_the_composer_line() {
    for (status, expected_clause) in [
        (TurnStatus::Failed, "the turn failed first"),
        (TurnStatus::Interrupted, "the turn was stopped first"),
    ] {
        // Into an empty draft: says why without mentioning prompt history.
        let session = working();
        let mut model = open_on(&session);
        let key = draft_key(&model, &session);
        let (steer, held) = admit(&mut model, &session, "Adjust plan", PromptDelivery::Steer);
        let turn_id = held.turns[0].id;

        update(
            &mut model,
            &held,
            vec![
                SessionChange::PromptWithdrawn {
                    prompt_id: steer.id,
                    withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
                },
                SessionChange::TurnStatusChanged {
                    turn_id,
                    status,
                    settled_at: None,
                },
            ],
        );

        assert_eq!(model.drafts().text(&key), "Adjust plan");
        let line = model
            .composer_line()
            .expect("the composer line explains why the steer came back")
            .to_owned();
        assert!(
            line.contains("was not sent") && line.contains(expected_clause),
            "{status:?}: {line}"
        );
        assert!(
            !line.contains("history"),
            "{status:?}: went to the empty draft, not history: {line}"
        );
        assert!(
            !["Turn", "Prompt", "Session", "Steer"]
                .iter()
                .any(|term| line.contains(term)),
            "no capitalised domain terms: {line}"
        );

        // Clearing and re-hydrating the settled snapshot never says it a second time.
        let settled = model.open().snapshot().expect("snapshot").clone();
        model.clear_composer_line();
        land(&mut model, &settled);
        assert_eq!(model.composer_line(), None, "said once, never repeated");

        // Into Prompt history when the composer already holds a draft: mentions history.
        let session = working();
        let mut model = open_on(&session);
        let key = draft_key(&model, &session);
        let (steer, held) = admit(&mut model, &session, "Second plan", PromptDelivery::Steer);
        write(&mut model, "Typing something else");
        let turn_id = held.turns[0].id;

        update(
            &mut model,
            &held,
            vec![
                SessionChange::PromptWithdrawn {
                    prompt_id: steer.id,
                    withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
                },
                SessionChange::TurnStatusChanged {
                    turn_id,
                    status,
                    settled_at: None,
                },
            ],
        );

        assert_eq!(model.drafts().text(&key), "Typing something else");
        assert!(recalled(&mut model, key).contains(&"Second plan".to_owned()));
        let line = model
            .composer_line()
            .expect("the composer line says it went to history");
        assert!(
            line.contains("was not sent")
                && line.contains(expected_clause)
                && line.contains("prompt history"),
            "{status:?}: {line}"
        );
    }
}

#[test]
fn multiple_steers_withdrawn_together_say_once_and_mention_prompt_history() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (first, held) = admit(&mut model, &session, "First steer", PromptDelivery::Steer);
    let (second, held) = admit(&mut model, &held, "Second steer", PromptDelivery::Steer);
    let turn_id = held.turns[0].id;

    update(
        &mut model,
        &held,
        vec![
            SessionChange::PromptWithdrawn {
                prompt_id: first.id,
                withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
            },
            SessionChange::PromptWithdrawn {
                prompt_id: second.id,
                withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
            },
            SessionChange::TurnStatusChanged {
                turn_id,
                status: TurnStatus::Failed,
                settled_at: None,
            },
        ],
    );

    assert_eq!(model.drafts().text(&key), "First steer");
    let line = model
        .composer_line()
        .expect("composer line says steers were not sent");
    assert!(
        line.contains("were not sent")
            && line.contains("the turn failed first")
            && line.contains("prompt history"),
        "unexpected line: {line}"
    );
}

#[test]
fn editing_a_refused_steer_restores_it_on_cancel_and_moves_prior_draft_to_history() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (steer, held) = admit(&mut model, &session, "Refused steer", PromptDelivery::Steer);
    let refused = refuse(&mut model, &held, &steer);
    write(&mut model, "Half-written draft");

    assert_eq!(
        act(&mut model, ReaderAct::PromoteQueuedPrompt(steer.id)).transition,
        ClientTransition::Continue,
        "a refused steer cannot be promoted by id either"
    );

    let applied = act(&mut model, ReaderAct::EditQueuedPrompt(steer.id));
    assert_eq!(
        applied.transition,
        ClientTransition::CancelPrompt {
            session: model.on_landing_origin(session.session.id),
            prompt_id: steer.id,
        }
    );
    // Until the Server confirms cancellation, the reader's draft stays untouched.
    assert_eq!(model.drafts().text(&key), "Half-written draft");

    // Once the Server reports the refused steer cancelled, it moves into the composer and the prior
    // draft moves into Prompt history.
    update(
        &mut model,
        &refused,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: steer.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert_eq!(model.drafts().text(&key), "Refused steer");
    assert_eq!(
        recalled(&mut model, key).first().map(String::as_str),
        Some("Half-written draft"),
        "whatever was being typed goes into Prompt history"
    );
}

#[test]
fn a_failed_edit_leaves_draft_history_card_and_followed_tracking_intact() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (queued, held) = admit(&mut model, &session, "Queued work", PromptDelivery::Queue);
    write(&mut model, "Current draft");
    let session_ref = model.on_landing_origin(session.session.id);

    let applied = act(&mut model, ReaderAct::EditQueuedPrompt(queued.id));
    assert_eq!(
        applied.transition,
        ClientTransition::CancelPrompt {
            session: session_ref.clone(),
            prompt_id: queued.id,
        }
    );
    assert_eq!(model.drafts().text(&key), "Current draft");

    // CancelPrompt fails (e.g. unreachable Remote or PromptNotPending): draft, history, card, and
    // followed tracking remain intact.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::PromptCancelFailed {
            session: session_ref,
            prompt_id: queued.id,
            error: "Could not reach remote".to_owned(),
        },
    );
    assert_eq!(model.drafts().text(&key), "Current draft");
    assert_eq!(model.composer_line(), Some("Could not reach remote"));
    assert_eq!(model.queued_prompts(session.session.id).len(), 1);

    // If the Prompt is later cancelled by someone else, the dropped edit must NOT hijack the draft.
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: queued.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert_eq!(model.drafts().text(&key), "Current draft");
    assert!(
        !recalled(&mut model, key).contains(&"Current draft".to_owned()),
        "failed edit must not displace the draft into history"
    );
}

#[test]
fn a_failed_edit_preserves_followed_tracking_across_a_later_server_stop() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (queued, held) = admit(&mut model, &session, "Still queued", PromptDelivery::Queue);
    let session_ref = model.on_landing_origin(session.session.id);

    act(&mut model, ReaderAct::EditQueuedPrompt(queued.id));
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::PromptCancelFailed {
            session: session_ref,
            prompt_id: queued.id,
            error: "Temporary failure".to_owned(),
        },
    );

    // Server stops and restarts, withdrawing stranded prompts: because `followed` was NOT dropped
    // on the failed edit, the Prompt still comes back to the empty composer.
    model.note_run_ended();
    let mut restored = held;
    restored.revision = shaman_protocol::SessionRevision(restored.revision.0 + 1);
    restored.prompts[0].status = PromptStatus::Cancelled;
    land(&mut model, &restored);
    assert_eq!(model.drafts().text(&key), "Still queued");
}

#[test]
fn double_clicked_edit_sends_no_second_cancel_and_concurrent_failures_stay_scoped() {
    let session = working();
    let mut model = open_on(&session);
    let key = draft_key(&model, &session);
    let (first, held) = admit(&mut model, &session, "First queued", PromptDelivery::Queue);
    let (second, held) = admit(&mut model, &held, "Second queued", PromptDelivery::Queue);
    write(&mut model, "Current draft");
    let session_ref = model.on_landing_origin(session.session.id);

    // Double-clicking Edit on `first` sends only one CancelPrompt.
    assert_eq!(
        act(&mut model, ReaderAct::EditQueuedPrompt(first.id)).transition,
        ClientTransition::CancelPrompt {
            session: session_ref.clone(),
            prompt_id: first.id,
        }
    );
    assert_eq!(
        act(&mut model, ReaderAct::EditQueuedPrompt(first.id)).transition,
        ClientTransition::Continue,
        "a second Edit for the same in-flight prompt sends no duplicate CancelPrompt"
    );

    // Start a concurrent Edit on `second` as well.
    assert_eq!(
        act(&mut model, ReaderAct::EditQueuedPrompt(second.id)).transition,
        ClientTransition::CancelPrompt {
            session: session_ref.clone(),
            prompt_id: second.id,
        }
    );

    // An unrelated PromotePrompt / SessionOperationFailed must NOT drop either awaited edit.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionOperationFailed {
            asked_from: Some(session_ref.clone()),
            error: "Compaction takes no steer".to_owned(),
        },
    );
    assert_eq!(model.composer_line(), Some("Compaction takes no steer"));

    // Failing `first`'s CancelPrompt drops ONLY `first`'s awaited edit; `second` remains awaited.
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::PromptCancelFailed {
            session: session_ref,
            prompt_id: first.id,
            error: "Prompt already started".to_owned(),
        },
    );
    assert_eq!(model.composer_line(), Some("Prompt already started"));
    assert_eq!(model.drafts().text(&key), "Current draft");

    // When `second`'s cancel lands, `second` STILL restores into the draft and moves prior draft
    // to history.
    let mut held = held;
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: second.id,
            status: PromptStatus::Cancelled,
        }],
    );
    held.revision = shaman_protocol::SessionRevision(held.revision.0 + 1);
    assert_eq!(model.drafts().text(&key), "Second queued");

    // A later cancel of `first` (dropped on PromptCancelFailed) does NOT overwrite the draft.
    update(
        &mut model,
        &held,
        vec![SessionChange::PromptStatusChanged {
            prompt_id: first.id,
            status: PromptStatus::Cancelled,
        }],
    );
    assert_eq!(model.drafts().text(&key), "Second queued");
    assert_eq!(
        recalled(&mut model, key).first().map(String::as_str),
        Some("Current draft"),
        "only the prior draft moved into history when second's edit settled"
    );
}
