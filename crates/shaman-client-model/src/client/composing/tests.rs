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
    let prompt = match applied.transition {
        crate::entrance::ClientTransition::CreateSession(request) => request.prompt,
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
