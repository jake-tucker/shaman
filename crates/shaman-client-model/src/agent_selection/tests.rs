//! The Agent Selections a reader chooses, with no Server: choices in, what is
//! asked of a Server and what the composer reads out.

use shaman_protocol::{AgentSelection, ModelId, Outlook, ProviderId, SessionRevision, Workspace};

use super::*;
use crate::{
    events::SessionEvent,
    fixtures::{root, snapshot},
};

fn model() -> ClientModel {
    ClientModel::new(Workspace::directory(root().to_path_buf()))
}

fn selection(model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new(model),
        options: Vec::new(),
    }
}

fn open(model: &mut ClientModel) -> SessionReference {
    let session = snapshot();
    let reference = model.in_outlook(session.session.id);
    model.open_route(reference.clone());
    model.unblock_session_events();
    model
        .take_session_event(SessionEvent::snapshot(session))
        .expect("a snapshot lands");
    reference
}

#[test]
fn the_landing_takes_a_choice_at_once_and_asks_its_server_to_confirm_it() {
    let mut model = model();

    let ask = model.choose_agent_selection(selection("fast"));

    assert_eq!(ask, Some(SelectionAsk::ConfirmLanding(selection("fast"))));
    assert_eq!(model.agent_selection(), Some(&selection("fast")));
}

#[test]
fn a_landing_choice_made_while_one_is_confirmed_is_asked_once_that_one_is_answered() {
    let mut model = model();
    model.choose_agent_selection(selection("fast"));

    assert_eq!(model.choose_agent_selection(selection("deep")), None);
    assert_eq!(
        model.take_landing_confirmation(selection("fast")),
        Some(SelectionAsk::ConfirmLanding(selection("deep")))
    );
    assert_eq!(model.take_landing_confirmation(selection("deep")), None);
    assert_eq!(model.landing_agent_selection(), Some(&selection("deep")));
}

#[test]
fn a_refused_landing_choice_falls_back_to_the_last_confirmed_and_says_why() {
    let mut model = model();
    model.choose_agent_selection(selection("fast"));
    model.take_landing_confirmation(selection("fast"));
    model.choose_agent_selection(selection("deep"));

    assert_eq!(
        model.take_landing_confirmation_failure("no".to_owned()),
        None
    );

    assert_eq!(model.landing_agent_selection(), Some(&selection("fast")));
    assert_eq!(model.composer_line(), Some("no"));
}

#[test]
fn choices_for_an_open_session_go_one_at_a_time_and_the_newest_waiting_wins() {
    let mut model = model();
    let session = open(&mut model);

    let Some(SelectionAsk::Update {
        session: asked,
        request,
    }) = model.choose_agent_selection(selection("fast"))
    else {
        panic!("the open Session is asked");
    };
    assert_eq!(asked, session);
    assert!(model.selection_update_pending());
    assert_eq!(model.choose_agent_selection(selection("middle")), None);
    assert_eq!(model.choose_agent_selection(selection("deep")), None);
    assert_eq!(model.agent_selection(), Some(&selection("deep")));

    let Some(SelectionAsk::Update { request: next, .. }) =
        model.take_selection_update(request.operation_id, selection("fast"))
    else {
        panic!("the newest waiting choice is asked next");
    };
    assert_eq!(next.selection, selection("deep"));
    assert_eq!(
        model.take_selection_update(next.operation_id, selection("deep")),
        None
    );
    assert!(!model.selection_update_pending());
    assert_eq!(model.agent_selection(), Some(&selection("deep")));
}

#[test]
fn a_stale_answer_moves_nothing() {
    let mut model = model();
    open(&mut model);
    model.choose_agent_selection(selection("fast"));

    assert_eq!(
        model.take_selection_update(
            shaman_protocol::AgentSelectionOperationId::new(),
            selection("other")
        ),
        None
    );
    assert!(model.selection_update_pending());
}

#[test]
fn the_sessions_own_word_answers_once_a_snapshot_lands() {
    let mut model = model();
    open(&mut model);
    let Some(SelectionAsk::Update { request, .. }) =
        model.choose_agent_selection(selection("fast"))
    else {
        panic!("the open Session is asked");
    };
    model.take_selection_update(request.operation_id, selection("fast"));
    assert_eq!(model.agent_selection(), Some(&selection("fast")));

    let mut again = snapshot();
    again.session.id = model.open().reference().expect("open").session_id;
    again.revision = SessionRevision(2);
    let taken = model
        .take_session_event(SessionEvent::snapshot(again))
        .expect("a snapshot lands");
    model.reconcile_submissions(&taken);

    assert_eq!(model.agent_selection(), None, "the Session names none");
}

#[test]
fn each_outlook_keeps_its_own_landing_selection() {
    let mut model = model();
    model.choose_agent_selection(selection("local"));
    model.take_landing_confirmation(selection("local"));
    model.remember_landing_selection();

    model.turn_to(Outlook::Remote("studio".to_owned()));
    model.resume_landing_selection();
    assert_eq!(model.landing_agent_selection(), None);

    model.remember_landing_selection();
    model.turn_to(Outlook::Local);
    model.resume_landing_selection();
    assert_eq!(model.landing_agent_selection(), Some(&selection("local")));
}
