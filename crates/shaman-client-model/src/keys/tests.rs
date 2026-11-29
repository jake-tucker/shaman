//! The composer's modes and the interrupt, through the model's entrance with
//! no Server and no runtime: the reader's presses in, what holds the keys and
//! what is asked out.

use std::time::Duration;

use shaman_protocol::{
    Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus, SessionRevision, SessionTimestamp,
    TurnStatus,
};

use super::*;
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    fixtures::{act, apply, land, model, moment_at, open_on, snapshot, submit, turn, write},
};

fn queued(text: &str, order: u64) -> Prompt {
    Prompt {
        id: PromptId::new(),
        text: text.to_owned(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Queue,
        admission_order: PromptOrder(order),
        status: PromptStatus::Pending,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }
}

#[test]
fn the_queued_prompts_take_the_keys_and_hand_the_one_selected_to_the_act_asked() {
    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![second.clone(), first.clone()];
    let mut model = open_on(&session);

    act(&mut model, ReaderAct::OpenQueuedPrompts);
    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts { selected: first.id },
        "the earliest admitted is selected first"
    );
    act(
        &mut model,
        ReaderAct::SelectQueuedPrompt(QueuedPromptStep::Next),
    );
    act(
        &mut model,
        ReaderAct::SelectQueuedPrompt(QueuedPromptStep::Next),
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts {
            selected: second.id
        }
    );

    let applied = act(&mut model, ReaderAct::CancelSelectedPrompt);
    assert_eq!(
        applied.transition,
        ClientTransition::CancelPrompt {
            session: model.in_outlook(session.session.id),
            prompt_id: second.id
        }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn with_nothing_queued_the_keys_stay_with_the_draft() {
    let mut model = open_on(&snapshot());

    act(&mut model, ReaderAct::OpenQueuedPrompts);

    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    assert_eq!(
        act(&mut model, ReaderAct::PromoteSelectedPrompt).transition,
        ClientTransition::Continue
    );
}

#[test]
fn the_leader_holds_the_keys_until_they_are_given_back() {
    let mut model = model();

    act(&mut model, ReaderAct::BeginLeader);
    assert_eq!(model.composer_mode(), ComposerMode::Leader);
    act(&mut model, ReaderAct::CloseComposerMode);
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_selection_whose_prompt_leaves_the_queue_moves_to_the_first_still_queued() {
    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![first.clone(), second.clone()];
    let mut model = open_on(&session);
    act(&mut model, ReaderAct::OpenQueuedPrompts);

    let mut next = session.clone();
    next.revision = SessionRevision(2);
    next.prompts[0].status = PromptStatus::Delivered;
    land(&mut model, &next);

    assert_eq!(
        model.composer_mode(),
        ComposerMode::QueuedPrompts {
            selected: second.id
        }
    );
}

#[test]
fn an_interrupt_asks_for_a_second_press_and_then_stops_the_working_turn_keeping_it_open() {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    session.turns = vec![working.clone()];
    let mut model = open_on(&session);
    let now = crate::fixtures::start();

    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: Some(working.id),
            armed_at: now
        }
    );

    let reference = model.in_outlook(session.session.id);
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(now))).transition,
        ClientTransition::InterruptSession {
            session: reference.clone()
        }
    );
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    let view = model.view(&reference).expect("the open Session's view");
    view.toggle_turn(working.id);
    assert!(
        view.is_turn_folded(working.id),
        "the interrupt had opened the Turn's Fold, so toggling folds it"
    );
}

#[test]
fn a_confirmation_left_too_long_lapses_on_the_tick() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    let armed = crate::fixtures::start();
    act(&mut model, ReaderAct::RequestInterrupt(moment_at(armed)));

    apply(
        &mut model,
        ClientEvent::Tick(moment_at(armed + Duration::from_millis(1))),
    );
    assert!(matches!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation { .. }
    ));

    let late = armed + INTERRUPT_CONFIRMATION_TIMEOUT;
    apply(&mut model, ClientEvent::Tick(moment_at(late)));
    assert_eq!(model.composer_mode(), ComposerMode::Draft);
}

#[test]
fn a_confirmation_pressed_too_late_is_a_first_press_again() {
    let mut session = snapshot();
    session.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&session);
    let armed = crate::fixtures::start();
    act(&mut model, ReaderAct::RequestInterrupt(moment_at(armed)));

    let late = armed + INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(1);
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(late))).transition,
        ClientTransition::Continue
    );
    assert_eq!(
        model.composer_mode(),
        ComposerMode::InterruptConfirmation {
            turn_id: session.turns.first().map(|turn| turn.id),
            armed_at: late
        },
        "the late press arms the gesture afresh"
    );
}

#[test]
fn with_nothing_to_stop_the_interrupt_key_is_inert() {
    let mut model = open_on(&snapshot());

    act(
        &mut model,
        ReaderAct::RequestInterrupt(moment_at(crate::fixtures::start())),
    );

    assert_eq!(model.composer_mode(), ComposerMode::Draft);
    assert_eq!(model.interrupt_target(false), None);
    assert_eq!(
        model.interrupt_target(true),
        Some(InterruptTarget::Subagents),
        "working Subagents the Client lists keep the Session going"
    );
}

#[test]
fn a_provisional_session_holds_a_confirmed_interrupt_until_its_session_arrives() {
    let mut model = model();
    write(&mut model, "Begin");
    submit(&mut model, PromptDelivery::Steer);
    let now = crate::fixtures::start();

    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    assert_eq!(
        act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(now))).transition,
        ClientTransition::Continue
    );

    assert!(
        model
            .provisional()
            .is_some_and(crate::submission::ProvisionalSession::interrupt_intent)
    );
    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    assert_eq!(
        model.composer_mode(),
        ComposerMode::Draft,
        "a claim holding the interrupt arms nothing more"
    );
}

#[test]
fn a_monitoring_sessions_interrupt_stops_its_watches_and_says_so_until_that_fails() {
    let mut session = snapshot();
    session.session.monitoring_since = Some(SessionTimestamp(7));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let now = crate::fixtures::start();

    act(&mut model, ReaderAct::RequestInterrupt(moment_at(now)));
    act(&mut model, ReaderAct::ConfirmInterrupt(moment_at(now)));
    assert!(model.watch_stop_requested(&reference, SessionTimestamp(7)));

    apply(
        &mut model,
        ClientEvent::SessionOperationFailed {
            asked_from: Some(reference.clone()),
            error: "could not stop".to_owned(),
        },
    );
    assert!(!model.watch_stop_requested(&reference, SessionTimestamp(7)));
    assert_eq!(model.composer_line(), Some("could not stop"));
}
