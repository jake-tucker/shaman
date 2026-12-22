//! The Agent Selections a reader chooses, through the model's entrance with
//! no Server: choices in, what is asked of a Server and what the composer
//! reads out.

use shaman_protocol::{
    AgentSelection, AgentSelectionOperationId, ModelId, Origin, ProviderId, SessionReference,
    SessionRevision,
};

use crate::{
    client::ClientModel,
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    fixtures::{act, apply, land, model, open_on, snapshot},
};

fn selection(model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new(model),
        options: Vec::new(),
    }
}

fn choose(model: &mut ClientModel, chosen: &str) -> ClientTransition {
    act(model, ReaderAct::ChooseAgentSelection(selection(chosen))).transition
}

fn confirmed(model: &mut ClientModel, chosen: &str) -> ClientTransition {
    apply(
        model,
        ClientEvent::LandingAgentSelectionConfirmed(selection(chosen)),
    )
    .transition
}

fn updated(
    model: &mut ClientModel,
    operation_id: AgentSelectionOperationId,
    chosen: &str,
) -> ClientTransition {
    apply(
        model,
        ClientEvent::AgentSelectionUpdated {
            operation_id,
            selection: selection(chosen),
        },
    )
    .transition
}

fn update(transition: ClientTransition) -> (SessionReference, AgentSelectionOperationId) {
    match transition {
        ClientTransition::UpdateAgentSelection { session, request } => {
            (session, request.operation_id)
        }
        other => panic!("expected an update, got {other:?}"),
    }
}

#[test]
fn the_landing_takes_a_choice_at_once_and_asks_its_server_to_confirm_it() {
    let mut model = model();

    assert_eq!(
        choose(&mut model, "fast"),
        ClientTransition::ConfirmLandingAgentSelection(selection("fast"))
    );
    assert_eq!(model.agent_selection(), Some(&selection("fast")));
}

#[test]
fn a_landing_choice_made_while_one_is_confirmed_is_asked_once_that_one_is_answered() {
    let mut model = model();
    choose(&mut model, "fast");

    assert_eq!(choose(&mut model, "deep"), ClientTransition::Continue);
    assert_eq!(
        confirmed(&mut model, "fast"),
        ClientTransition::ConfirmLandingAgentSelection(selection("deep"))
    );
    assert_eq!(confirmed(&mut model, "deep"), ClientTransition::Continue);
    assert_eq!(model.landing_agent_selection(), Some(&selection("deep")));
}

#[test]
fn a_refused_landing_choice_falls_back_to_the_last_confirmed_and_says_why() {
    let mut model = model();
    choose(&mut model, "fast");
    confirmed(&mut model, "fast");
    choose(&mut model, "deep");

    let applied = apply(
        &mut model,
        ClientEvent::LandingAgentSelectionConfirmationFailed("no".to_owned()),
    );

    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(model.landing_agent_selection(), Some(&selection("fast")));
    assert_eq!(model.composer_line(), Some("no"));
}

#[test]
fn choices_for_an_open_session_go_one_at_a_time_and_the_newest_waiting_wins() {
    let session = snapshot();
    let mut model = open_on(&session);
    let reference = model.on_landing_origin(session.session.id);

    let (asked, first) = update(choose(&mut model, "fast"));
    assert_eq!(asked, reference);
    assert!(model.selection_update_pending());
    assert_eq!(choose(&mut model, "middle"), ClientTransition::Continue);
    assert_eq!(choose(&mut model, "deep"), ClientTransition::Continue);
    assert_eq!(model.agent_selection(), Some(&selection("deep")));

    let (_, next) = update(updated(&mut model, first, "fast"));
    assert_eq!(
        updated(&mut model, next, "deep"),
        ClientTransition::Continue
    );
    assert!(!model.selection_update_pending());
    assert_eq!(model.agent_selection(), Some(&selection("deep")));
}

#[test]
fn a_refused_choice_for_an_open_session_is_said_and_a_newer_one_waiting_goes_instead() {
    let mut model = open_on(&snapshot());
    let (_, first) = update(choose(&mut model, "fast"));

    let refused = apply(
        &mut model,
        ClientEvent::AgentSelectionUpdateFailed {
            operation_id: first,
            error: "unknown model".to_owned(),
        },
    );
    assert_eq!(refused.transition, ClientTransition::Continue);
    assert_eq!(model.composer_line(), Some("unknown model"));

    let (_, second) = update(choose(&mut model, "fast"));
    choose(&mut model, "deep");
    let superseded = apply(
        &mut model,
        ClientEvent::AgentSelectionUpdateFailed {
            operation_id: second,
            error: "unknown model".to_owned(),
        },
    );
    let (_, third) = update(superseded.transition);
    assert_ne!(third, second);
}

#[test]
fn a_stale_answer_moves_nothing() {
    let mut model = open_on(&snapshot());
    choose(&mut model, "fast");

    assert_eq!(
        updated(&mut model, AgentSelectionOperationId::new(), "other"),
        ClientTransition::Continue
    );
    assert!(model.selection_update_pending());
}

#[test]
fn the_sessions_own_word_answers_once_a_snapshot_lands() {
    let session = snapshot();
    let mut model = open_on(&session);
    let (_, first) = update(choose(&mut model, "fast"));
    updated(&mut model, first, "fast");
    assert_eq!(model.agent_selection(), Some(&selection("fast")));

    let mut again = session.clone();
    again.revision = SessionRevision(2);
    land(&mut model, &again);

    assert_eq!(model.agent_selection(), None, "the Session names none");
}

#[test]
fn each_origin_keeps_its_own_landing_selection() {
    let mut model = model();
    choose(&mut model, "local");
    confirmed(&mut model, "local");

    act(
        &mut model,
        ReaderAct::MoveLanding(Origin::Remote("studio".to_owned())),
    );
    assert_eq!(model.landing_agent_selection(), None);

    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(model.landing_agent_selection(), Some(&selection("local")));
}

#[test]
fn moving_the_landing_lets_go_of_what_was_asked_of_the_session_left() {
    let mut model = open_on(&snapshot());
    choose(&mut model, "fast");

    act(
        &mut model,
        ReaderAct::MoveLanding(Origin::Remote("studio".to_owned())),
    );

    assert!(!model.selection_update_pending());
}

#[test]
fn opening_the_landing_from_a_session_finds_the_agent_it_was_left_with() {
    let mut model = crate::fixtures::model();
    crate::fixtures::act(
        &mut model,
        ReaderAct::ChooseAgentSelection(selection("careful")),
    );
    let session = snapshot();
    crate::fixtures::open_at(&mut model, Origin::Local, &session);
    let (_, first) = update(choose(&mut model, "fast"));
    updated(&mut model, first, "fast");

    let applied = crate::fixtures::open_landing(&mut model);

    assert!(applied.left);
    assert_eq!(model.landing_agent_selection(), Some(&selection("careful")));
    assert!(model.open().route().is_none());
}
