//! What a Client reads of the composer from the model: what its one button stands for, whether the interrupt is
//! armed, when that lapses, and what the reader is told of it.

use shaman_protocol::{PromptDelivery, SessionTimestamp, TurnStatus};

use crate::{
    draft::DraftKey,
    entrance::ReaderAct,
    fixtures::{act, model, moment, open_on, snapshot, start, submit, turn, write},
    keys::{ComposerAct, ComposerButton, INTERRUPT_CONFIRMATION_TIMEOUT},
};

fn button(act: ComposerAct) -> ComposerButton {
    ComposerButton { act, enabled: true }
}

#[test]
fn the_button_is_stop_with_nothing_typed_and_something_to_interrupt_and_what_return_does_otherwise()
{
    let mut idle = open_on(&snapshot());
    assert_eq!(idle.composer_button(false), button(ComposerAct::Send));
    write(&mut idle, "begin");
    assert_eq!(idle.composer_button(false), button(ComposerAct::Send));

    let mut working = snapshot();
    working.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&working);
    assert_eq!(
        model.composer_button(false),
        button(ComposerAct::Stop { armed: false })
    );
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert_eq!(
        model.composer_button(false),
        button(ComposerAct::Stop { armed: true })
    );
    write(&mut model, "and also");
    assert_eq!(
        model.composer_button(false),
        button(ComposerAct::Steer),
        "something typed under a Turn at work steers it"
    );
}

#[test]
fn something_to_interrupt_with_no_turn_at_work_is_stopped_but_a_draft_written_to_it_is_sent() {
    // Working for a Prompt it has not delivered: no Turn to steer.
    let mut session = snapshot();
    session.session.working_since = Some(SessionTimestamp(1));
    let mut model = open_on(&session);
    assert_eq!(
        model.composer_button(false),
        button(ComposerAct::Stop { armed: false })
    );
    write(&mut model, "next");
    assert_eq!(model.composer_button(false), button(ComposerAct::Send));
}

#[test]
fn the_button_cannot_be_pressed_where_a_submission_would_send_nothing() {
    // On its way.
    let mut loading = model();
    let target = loading.in_outlook(snapshot().session.id);
    act(&mut loading, ReaderAct::OpenSession(target, moment()));
    write(&mut loading, "early");
    assert_eq!(
        loading.composer_button(false),
        ComposerButton {
            act: ComposerAct::Send,
            enabled: false
        }
    );

    // A Prompt on its way, unanswered.
    let mut model = open_on(&snapshot());
    write(&mut model, "first");
    submit(&mut model, PromptDelivery::Steer);
    write(&mut model, "second");
    assert!(!model.composer_button(false).enabled);
}

#[test]
fn a_provisional_session_is_stopped_and_once_refused_is_tried_again_with_nothing_typed() {
    let mut model = model();
    write(&mut model, "begin here");
    let applied = submit(&mut model, PromptDelivery::Steer);
    let (attempt, prompt) = match applied.transition {
        crate::entrance::ClientTransition::CreateSession { attempt, request } => {
            (attempt, request.prompt)
        }
        other => panic!("expected a creation, got {other:?}"),
    };
    assert_eq!(
        model.composer_button(false),
        button(ComposerAct::Stop { armed: false }),
        "a claim on its way is stopped"
    );
    write(&mut model, "meanwhile");
    assert_eq!(
        model.composer_button(false),
        ComposerButton {
            act: ComposerAct::Send,
            enabled: false
        },
        "a draft written to it waits"
    );
    model.drafts_mut().draft_mut(DraftKey::Landing).clear();

    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );
    assert_eq!(model.composer_button(false), button(ComposerAct::Retry));
    write(&mut model, "another");
    assert_eq!(
        model.composer_button(false),
        button(ComposerAct::Send),
        "what is typed goes in its place"
    );
}

#[test]
fn a_refused_creation_is_said_in_the_models_words() {
    assert_eq!(
        crate::submission::creation_refused("no room"),
        "Could not create session: no room"
    );
}

#[test]
fn an_armed_interrupt_says_so_and_lapses_when_the_model_says() {
    let mut working = snapshot();
    working.turns = vec![turn(None, TurnStatus::Active)];
    let mut model = open_on(&working);
    assert!(!model.interrupt_armed());
    assert_eq!(model.interrupt_lapses_at(), None);
    assert_eq!(model.interrupt_armed_said("esc", false), None);

    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    assert!(model.interrupt_armed());
    let lapses = model
        .interrupt_lapses_at()
        .expect("an armed interrupt lapses");
    assert_eq!(lapses, start() + INTERRUPT_CONFIRMATION_TIMEOUT);
    assert_eq!(
        model.interrupt_armed_said("esc", false).as_deref(),
        Some("esc again to interrupt")
    );

    model.settle_composer_mode(crate::fixtures::moment_at(
        lapses - std::time::Duration::from_millis(1),
    ));
    assert!(model.interrupt_armed(), "it stands until the lapse");
    model.settle_composer_mode(crate::fixtures::moment_at(lapses));
    assert!(!model.interrupt_armed(), "settled at the lapse, it is gone");
    assert_eq!(model.interrupt_lapses_at(), None);
}

/// A model whose first Prompt, `begin here`, was sent from the Landing: answers the creation asked.
fn claiming() -> (
    crate::client::ClientModel,
    shaman_protocol::CreateSessionRequest,
) {
    let mut model = model();
    write(&mut model, "begin here");
    let applied = submit(&mut model, PromptDelivery::Steer);
    let crate::entrance::ClientTransition::CreateSession { request, .. } = applied.transition
    else {
        panic!("expected a creation, got {:?}", applied.transition);
    };
    (model, request)
}

fn refuse(model: &mut crate::client::ClientModel, request: &shaman_protocol::CreateSessionRequest) {
    let attempt = model
        .current_creation_attempt()
        .expect("pending creation attempt");
    crate::fixtures::apply(
        model,
        crate::entrance::ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "no room".to_owned(),
        },
    );
}

#[test]
fn the_refusals_own_try_again_asks_for_the_claims_prompt_and_leaves_the_draft_written_meanwhile() {
    let (mut model, request) = claiming();
    refuse(&mut model, &request);
    write(&mut model, "something else");
    let applied = act(
        &mut model,
        ReaderAct::RetryClaim {
            landing: crate::fixtures::landing(),
        },
    );
    let crate::entrance::ClientTransition::CreateSession { request: again, .. } =
        applied.transition
    else {
        panic!("expected a creation, got {:?}", applied.transition);
    };
    assert_eq!(again.prompt, request.prompt);
    assert_eq!(again.session_id, request.session_id, "the same Session");
    assert_eq!(
        model.drafts().text(&DraftKey::Landing),
        "something else",
        "the draft stays"
    );
    assert!(model.provisional().is_some_and(|claim| !claim.refused()));
}

#[test]
fn an_interrupt_held_for_the_claim_says_interrupting_and_offers_nothing_more_to_press() {
    let (mut model, _) = claiming();
    act(&mut model, ReaderAct::RequestInterrupt(moment()));
    act(&mut model, ReaderAct::ConfirmInterrupt(moment()));
    assert_eq!(
        model.composer_button(false),
        ComposerButton {
            act: ComposerAct::Interrupting,
            enabled: false
        }
    );
    assert_eq!(
        model.interrupt_requested_said().as_deref(),
        Some("interrupting…")
    );
}

#[test]
fn a_creation_carries_the_claims_identity() {
    let (model, request) = claiming();
    assert_eq!(
        request.session_id,
        model
            .provisional()
            .map(crate::submission::ProvisionalSession::session_id)
    );
}

#[test]
fn a_creation_the_run_ended_before_answering_is_asked_again_as_the_next_runs_server_answers() {
    let (mut model, request) = claiming();
    model.note_run_ended();
    let applied =
        crate::fixtures::own_server_answers(&mut model, shaman_protocol::SessionId::new());
    match applied.transition {
        crate::entrance::ClientTransition::CreateSession {
            request: retried, ..
        } => {
            assert_eq!(
                retried, request,
                "the same creation, by the claim's identity, so a Session already begun answers"
            );
        }
        other => panic!("expected CreateSession retry, got {other:?}"),
    }
    let again = crate::fixtures::own_server_answers(&mut model, shaman_protocol::SessionId::new());
    assert_eq!(
        again.transition,
        crate::entrance::ClientTransition::Continue,
        "asked once"
    );
}

#[test]
fn a_server_lost_with_its_client_still_running_asks_no_creation_again() {
    // The TUI's requests outlive the loss and are answered, a refusal among the answers.
    let (mut model, _) = claiming();
    let applied = crate::fixtures::replace_own_server(&mut model);
    assert_eq!(
        applied.transition,
        crate::entrance::ClientTransition::Continue
    );
}
