//! Steers a completed Turn left waiting, held at the Provider-neutral seam
//! where a Continuation comes between that Turn and the next (ADR 0087): the
//! first waiting begins the next Turn, and the rest steer it, in the order
//! written, a steer written while the Continuation runs among them. The
//! cases under each scripted adapter are `crate::support::waiting_steer`'s.

use crate::session_integration::support::{WorkingTurn, read_session_until, working_turn};
use crate::support::PROGRESS_DEADLINE;
use shaman::{
    protocol::{
        AdmitPromptRequest, InitialPrompt, Prompt, PromptDelivery, PromptId, PromptStatus,
        SessionSnapshot, TurnStatus,
    },
    provider::ProviderEvent,
};
use tokio::time::timeout;

async fn steer(fixture: &WorkingTurn, text: &str) -> Prompt {
    let descriptor = fixture.server.descriptor();
    fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .json(&AdmitPromptRequest {
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: text.to_owned(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            delivery: PromptDelivery::Steer,
        })
        .send()
        .await
        .expect("send a steer")
        .error_for_status()
        .expect("the steer is admitted")
        .json()
        .await
        .expect("decode the steer")
}

async fn read_until(
    fixture: &WorkingTurn,
    what: &str,
    predicate: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        what,
        predicate,
    )
    .await
}

/// Two steers the working Turn's Provider refused wait as that Turn
/// completes, and its Provider resumes its own loop before the next Turn can
/// begin: a Continuation, which the actor stops to make way for the first
/// waiting steer. A steer written while it runs joins the two waiting, so
/// the first begins the next Turn and the second, then the one written
/// during the Continuation, steer it, in the order written.
#[tokio::test]
async fn a_steer_written_during_a_continuation_steers_the_turn_the_first_carried_steer_begins() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "waiting-steers-continuation").await;
    let first_turn = read_until(&fixture, "the first Turn works", |s| {
        s.turns.first().is_some_and(|turn| turn.agent.is_some())
    })
    .await
    .turns[0]
        .clone();
    let s1 = steer(&fixture, "S1 refused, begins the next Turn").await;
    timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("S1 is offered to the working Turn")
        .fail("not now");
    let s2 = steer(&fixture, "S2 refused, steers the next Turn").await;
    timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("S2 is offered to the working Turn")
        .fail("not now");
    read_until(&fixture, "both are refused", |s| {
        [s1.id, s2.id].iter().all(|id| {
            s.prompts
                .iter()
                .any(|prompt| prompt.id == *id && prompt.refused_in == Some(first_turn.id))
        })
    })
    .await;

    // The Turn completes, and the Provider's own loop goes on at once.
    fixture.provider_session.emit(ProviderEvent::TurnCompleted);
    fixture
        .provider_session
        .emit(ProviderEvent::ContinuationStarted {
            selection: first_turn
                .agent
                .clone()
                .expect("the first Turn names its Agent")
                .selection,
        });
    let stopping = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_interrupt())
        .await
        .expect("the Continuation is stopped to make way for the waiting steer");
    let continuing = read_until(&fixture, "a Continuation runs", |s| {
        s.turns.len() == 2 && s.turns[1].prompt_id.is_none()
    })
    .await;
    assert_eq!(continuing.turns[0].status, TurnStatus::Completed);
    let s3 = steer(&fixture, "S3 written during the Continuation").await;
    stopping.succeed();
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;

    let next = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the next Turn begins");
    assert_eq!(
        next.prompt(),
        s1.text,
        "the first waiting begins the next Turn"
    );
    next.succeed();
    for (written, text) in [(s2.id, &s2.text), (s3.id, &s3.text)] {
        let steered = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
            .await
            .unwrap_or_else(|_| panic!("{text} steers the next Turn"));
        assert_eq!(steered.prompt(), *text, "in the order written");
        steered.succeed();
        read_until(&fixture, "the steer is delivered", |s| {
            s.prompts
                .iter()
                .any(|prompt| prompt.id == written && prompt.status == PromptStatus::Delivered)
        })
        .await;
    }
    let steered = read_until(&fixture, "each is taken by the next Turn", |s| {
        s.turns.len() == 3
    })
    .await;
    let next_turn = steered.turns[2].id;
    assert_eq!(steered.turns[2].prompt_id, Some(s1.id));
    for id in [s1.id, s2.id, s3.id] {
        let read = steered
            .prompts
            .iter()
            .find(|prompt| prompt.id == id)
            .expect("the Session holds the steer");
        assert_eq!(
            read.taken.map(|taken| taken.turn_id),
            Some(next_turn),
            "{}",
            read.text
        );
    }
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}
