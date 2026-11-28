//! The composer's modes and the interrupt, with no Server and no runtime:
//! the reader's presses in, what holds the keys and what is asked out.

use std::time::{Duration, Instant};

use shaman_protocol::{
    ExecutionDirectoryStatus, InitialPrompt, Prompt, PromptDelivery, PromptId, PromptOrder,
    PromptStatus, SessionRevision, SessionSnapshot, SessionTimestamp, Turn, TurnId, TurnStatus,
    Workspace,
};

use super::*;
use crate::{
    events::SessionEvent,
    fixtures::{root, snapshot},
    submission::{LandingStand, Submitted},
};

fn model() -> ClientModel {
    ClientModel::new(Workspace::directory(root().to_path_buf()))
}

fn reach(now: Instant) -> InterruptReach {
    InterruptReach {
        subagents_working: false,
        now,
    }
}

fn open_on(session: &SessionSnapshot) -> ClientModel {
    let mut model = model();
    model.open_route(model.in_outlook(session.session.id));
    model.unblock_session_events();
    model
        .take_session_event(SessionEvent::snapshot(session.clone()))
        .expect("a snapshot lands");
    model
}

fn turn(status: TurnStatus) -> Turn {
    Turn {
        id: TurnId::new(),
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status,
        started_at: Some(SessionTimestamp(1_000)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    }
}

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
    }
}

#[test]
fn the_queued_prompts_take_the_keys_and_hand_the_one_selected_to_the_act_asked() {
    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![second.clone(), first.clone()];
    let mut model = open_on(&session);

    model.open_queued_prompts();
    assert_eq!(
        model.command_mode(),
        CommandMode::QueuedPrompts { selected: first.id },
        "the earliest admitted is selected first"
    );
    model.select_queued_prompt(QueuedPromptStep::Next);
    model.select_queued_prompt(QueuedPromptStep::Next);
    assert_eq!(
        model.command_mode(),
        CommandMode::QueuedPrompts {
            selected: second.id
        }
    );

    let (asked, prompt_id) = model.take_selected_prompt().expect("one is selected");
    assert_eq!(asked, model.in_outlook(session.session.id));
    assert_eq!(prompt_id, second.id);
    assert_eq!(model.command_mode(), CommandMode::Composer);
}

#[test]
fn with_nothing_queued_the_keys_stay_with_the_draft() {
    let session = snapshot();
    let mut model = open_on(&session);

    model.open_queued_prompts();

    assert_eq!(model.command_mode(), CommandMode::Composer);
}

#[test]
fn a_selection_whose_prompt_leaves_the_queue_moves_to_the_first_still_queued() {
    let mut session = snapshot();
    let first = queued("first", 1);
    let second = queued("second", 2);
    session.prompts = vec![first.clone(), second.clone()];
    let mut model = open_on(&session);
    model.open_queued_prompts();

    let mut next = session.clone();
    next.revision = SessionRevision(2);
    next.prompts[0].status = PromptStatus::Delivered;
    model
        .take_session_event(SessionEvent::snapshot(next))
        .expect("a snapshot lands");
    model.reconcile_command_mode(reach(Instant::now()));

    assert_eq!(
        model.command_mode(),
        CommandMode::QueuedPrompts {
            selected: second.id
        }
    );
}

#[test]
fn an_interrupt_asks_for_a_second_press_and_then_stops_the_working_turn_keeping_it_open() {
    let mut session = snapshot();
    let working = turn(TurnStatus::Active);
    session.turns = vec![working.clone()];
    let mut model = open_on(&session);
    let now = Instant::now();

    model.request_interrupt(reach(now));
    assert_eq!(
        model.command_mode(),
        CommandMode::InterruptConfirmation {
            turn_id: Some(working.id),
            armed_at: now
        }
    );

    let reference = model.in_outlook(session.session.id);
    match model.confirm_interrupt(reach(now)) {
        Interrupted::Session(asked) => assert_eq!(asked, reference),
        other => panic!("expected the Session interrupted, got {other:?}"),
    }
    assert_eq!(model.command_mode(), CommandMode::Composer);
    let view = model.view(&reference).expect("the open Session's view");
    view.toggle_turn(working.id);
    assert!(
        view.is_turn_folded(working.id),
        "the interrupt had opened the Turn's Fold, so toggling folds it"
    );
}

#[test]
fn a_confirmation_left_too_long_is_a_first_press_again() {
    let mut session = snapshot();
    session.turns = vec![turn(TurnStatus::Active)];
    let mut model = open_on(&session);
    let armed = Instant::now();
    model.request_interrupt(reach(armed));

    let late = armed + INTERRUPT_CONFIRMATION_TIMEOUT + Duration::from_millis(1);
    assert!(matches!(
        model.confirm_interrupt(reach(late)),
        Interrupted::Nothing
    ));
    assert_eq!(
        model.command_mode(),
        CommandMode::InterruptConfirmation {
            turn_id: session.turns.first().map(|turn| turn.id),
            armed_at: late
        },
        "the late press arms the gesture afresh"
    );
}

#[test]
fn with_nothing_to_stop_the_interrupt_key_is_inert() {
    let session = snapshot();
    let mut model = open_on(&session);

    model.request_interrupt(reach(Instant::now()));

    assert_eq!(model.command_mode(), CommandMode::Composer);
    assert_eq!(model.interrupt_target(false), None);
    assert_eq!(
        model.interrupt_target(true),
        Some(InterruptTarget::Subagents),
        "working Subagents the Client lists keep the Session going"
    );
}

#[test]
fn an_interrupt_of_a_session_working_for_a_prompt_withdraws_it_back_to_the_draft() {
    let mut session = snapshot();
    session.session.working_since = Some(SessionTimestamp(1));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let key = crate::draft::DraftKey::Session(reference.clone());
    let draft = model.drafts_mut().draft_mut(key.clone());
    draft.replace(0..0, "Go").expect("an empty span");
    let stand = LandingStand {
        execution_directory: None,
        execution_status: ExecutionDirectoryStatus::Available,
        new_worktree: None,
        resolving: None,
        agent_selection: None,
    };
    let Submitted::Admit { request, .. } = model.submit(PromptDelivery::Steer, &stand) else {
        panic!("the Prompt goes to the open Session");
    };
    let prompt: InitialPrompt = request.prompt;
    let mut waiting = session.clone();
    waiting.revision = SessionRevision(2);
    waiting.prompts.push(Prompt {
        delivery: PromptDelivery::Steer,
        ..queued(&prompt.text, 1)
    });
    waiting.prompts[0].id = prompt.id;
    let taken = model
        .take_session_event(SessionEvent::snapshot(waiting.clone()))
        .expect("a snapshot lands");
    model.reconcile_submissions(&taken);
    let now = Instant::now();

    model.request_interrupt(reach(now));
    assert!(matches!(
        model.confirm_interrupt(reach(now)),
        Interrupted::Session(_)
    ));

    let mut withdrawn = waiting.clone();
    withdrawn.revision = SessionRevision(3);
    withdrawn.prompts[0].status = PromptStatus::Cancelled;
    let taken = model
        .take_session_event(SessionEvent::snapshot(withdrawn))
        .expect("a snapshot lands");
    model.reconcile_submissions(&taken);
    assert_eq!(model.drafts().text(&key), "Go");
}

#[test]
fn a_provisional_session_holds_a_confirmed_interrupt_until_its_session_arrives() {
    let mut model = model();
    let draft = model
        .drafts_mut()
        .draft_mut(crate::draft::DraftKey::Landing);
    draft.replace(0..0, "Begin").expect("an empty span");
    let stand = LandingStand {
        execution_directory: Some(root().to_path_buf()),
        execution_status: ExecutionDirectoryStatus::Available,
        new_worktree: None,
        resolving: None,
        agent_selection: None,
    };
    model.submit(PromptDelivery::Steer, &stand);
    let now = Instant::now();

    model.request_interrupt(reach(now));
    assert!(matches!(
        model.confirm_interrupt(reach(now)),
        Interrupted::Nothing
    ));

    assert!(
        model
            .provisional()
            .is_some_and(crate::submission::ProvisionalSession::interrupt_intent)
    );
    model.request_interrupt(reach(now));
    assert_eq!(
        model.command_mode(),
        CommandMode::Composer,
        "a claim holding the interrupt arms nothing more"
    );
}

#[test]
fn a_monitoring_sessions_interrupt_stops_its_watches_and_says_so_until_that_fails() {
    let mut session = snapshot();
    session.session.monitoring_since = Some(SessionTimestamp(7));
    let mut model = open_on(&session);
    let reference = model.in_outlook(session.session.id);
    let now = Instant::now();

    model.request_interrupt(reach(now));
    assert!(matches!(
        model.confirm_interrupt(reach(now)),
        Interrupted::Session(_)
    ));
    assert!(model.watch_stop_requested(&reference, SessionTimestamp(7)));

    model.forget_watch_stop();
    assert!(!model.watch_stop_requested(&reference, SessionTimestamp(7)));
}
