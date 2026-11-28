//! A promotion ("Steer now") of a queued Prompt is carried out as the
//! admission of a steer made at that moment (#810): under a working Turn
//! that takes a steer its Provider is asked at once, under a Continuation it
//! begins a Turn of its own, and promoting one already a steer changes
//! nothing. Each is held here at the provider-neutral seam; the probe's cases
//! under each scripted adapter are `crate::support::promoted_prompt`'s, and
//! the refusals under a requested Compaction, a Skill Claude takes in no
//! steer and a Worktree recreated under a working Agent stand beside the
//! admissions they mirror.

use crate::session_integration::support::{WorkingTurn, read_session_until, working_turn};
use crate::support::PROGRESS_DEADLINE;
use shaman::{
    protocol::{
        AdmitPromptRequest, InitialPrompt, Prompt, PromptDelivery, PromptId, PromptStatus,
        SessionSnapshot, TurnStatus,
    },
    provider::{ProviderEvent, ProviderSubagentId},
};
use tokio::time::{Duration, timeout};

/// How long a case waits to see that a Provider is asked nothing more.
const QUIET: Duration = Duration::from_millis(100);

fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

async fn queue(fixture: &WorkingTurn, text: &str) -> Prompt {
    let descriptor = fixture.server.descriptor();
    fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .json(&AdmitPromptRequest {
            prompt: prompt(text),
            delivery: PromptDelivery::Queue,
        })
        .send()
        .await
        .expect("queue a Prompt")
        .error_for_status()
        .expect("the Prompt is queued")
        .json()
        .await
        .expect("decode the queued Prompt")
}

async fn promote(fixture: &WorkingTurn, prompt: PromptId) -> Prompt {
    let descriptor = fixture.server.descriptor();
    fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts/{prompt}/promote",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("promote the queued Prompt")
        .error_for_status()
        .expect("the queued Prompt is promoted")
        .json()
        .await
        .expect("decode the promoted Prompt")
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

fn status_of(snapshot: &SessionSnapshot, prompt: PromptId) -> PromptStatus {
    snapshot
        .prompts
        .iter()
        .find(|read| read.id == prompt)
        .expect("the Session holds the Prompt")
        .status
}

/// Under a working Turn, a promoted Prompt is bound to that Turn and its
/// Provider asked to steer with it at once; it reads delivered as the
/// Provider takes it, a Message of that Turn, and begins no Turn of its own.
/// Promoted again it changes nothing and asks the Provider nothing more:
/// answered as the steer it is while it waits, and refused as no longer
/// waiting once delivered.
#[tokio::test]
async fn a_promoted_prompt_steers_the_working_turn_at_once() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "promotion-steers-at-once").await;
    let queued = queue(&fixture, "B promoted to steer").await;
    let behind = queue(&fixture, "D left queued behind it").await;

    let promoted = promote(&fixture, queued.id).await;
    assert_eq!(promoted.delivery, PromptDelivery::Steer);
    assert_eq!(promoted.status, PromptStatus::Pending);
    let steer = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the Provider is asked to steer with the promoted Prompt at once");
    assert_eq!(steer.prompt(), "B promoted to steer");
    let again = promote(&fixture, queued.id).await;
    assert_eq!(
        (again.delivery, again.status),
        (PromptDelivery::Steer, PromptStatus::Pending),
        "promoting a steer still waiting on its Provider changes nothing"
    );
    steer.succeed();

    let delivered = read_until(&fixture, "the promoted Prompt is delivered", |snapshot| {
        status_of(snapshot, queued.id) == PromptStatus::Delivered
    })
    .await;
    let working = delivered.turns[0].id;
    assert!(
        delivered
            .messages
            .iter()
            .any(|message| message.turn_id == working && message.content == "B promoted to steer"),
        "the promoted Prompt stands in the Turn it steered"
    );
    assert_eq!(delivered.turns.len(), 1, "it begins no Turn of its own");
    assert_eq!(status_of(&delivered, behind.id), PromptStatus::Pending);
    let descriptor = fixture.server.descriptor();
    let after = fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts/{}/promote",
            descriptor.base_url, fixture.session_id, queued.id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("promote the delivered Prompt");
    assert_eq!(
        after.status(),
        reqwest::StatusCode::CONFLICT,
        "a delivered Prompt is refused as no longer waiting, as it always was"
    );
    tokio::time::sleep(QUIET).await;
    assert!(
        fixture.provider_session.try_next_steer().is_none(),
        "a promotion of a steer asks its Provider nothing more"
    );

    // The Prompt left queued still begins the next Turn.
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let next = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the Prompt left queued begins the next Turn");
    assert_eq!(next.prompt(), "D left queued behind it");
    next.succeed();
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// A steer its Provider refuses stays waiting, as an admitted one does: the
/// promotion was carried out, and the refusal is the Provider's.
#[tokio::test]
async fn a_promoted_prompt_its_provider_refuses_waits_as_an_admitted_steer_does() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "promotion-refused-by-provider").await;
    let queued = queue(&fixture, "B the Provider refuses").await;
    promote(&fixture, queued.id).await;
    timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the Provider is asked to steer")
        .fail("not now");
    let refused = read_until(&fixture, "the refusal is recorded", |snapshot| {
        snapshot.activities.iter().any(|activity| {
            matches!(activity, shaman::protocol::Activity::Error { text, .. } if text.contains("not now"))
        })
    })
    .await;
    let read = refused
        .prompts
        .iter()
        .find(|read| read.id == queued.id)
        .expect("the Session holds the Prompt");
    assert_eq!(
        (read.delivery, read.status),
        (PromptDelivery::Steer, PromptStatus::Pending)
    );
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// Under a Continuation, which takes no steer, a promoted Prompt begins a
/// Turn of its own, settling the Continuation first as any Prompt delivered
/// then does, ahead of a Prompt queued before it.
#[tokio::test]
async fn a_promotion_under_a_continuation_begins_a_turn_of_its_own() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "promotion-under-continuation").await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("task-1"),
            name: "Explore".to_owned(),
            description: "Map the provider seams".to_owned(),
            delegation: None,
        })
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::AgentMessageStarted)
        .await;
    read_until(&fixture, "a Continuation is running", |snapshot| {
        snapshot.turns.len() == 2
            && snapshot.turns[1].status == TurnStatus::Active
            && snapshot.turns[1].prompt_id.is_none()
    })
    .await;
    let earlier = queue(&fixture, "C queued behind the Continuation").await;
    let queued = queue(&fixture, "B promoted under the Continuation").await;
    tokio::time::sleep(QUIET).await;
    assert!(
        fixture.provider_session.try_next_turn().is_none(),
        "a queued Prompt waits behind the Continuation"
    );

    let promoted = promote(&fixture, queued.id).await;
    assert_eq!(promoted.delivery, PromptDelivery::Steer);
    let turn = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the promoted Prompt begins a Turn of its own");
    assert_eq!(turn.prompt(), "B promoted under the Continuation");
    turn.succeed();
    assert!(
        fixture.provider_session.try_next_steer().is_none(),
        "the Continuation is never steered"
    );
    let began = read_until(&fixture, "the promoted Prompt's Turn begins", |snapshot| {
        snapshot
            .turns
            .iter()
            .any(|turn| turn.prompt_id == Some(queued.id) && turn.status == TurnStatus::Active)
    })
    .await;
    assert_eq!(
        began.turns[1].status,
        TurnStatus::Completed,
        "the Continuation settled before the promoted Prompt's Turn began"
    );
    assert_eq!(status_of(&began, queued.id), PromptStatus::Delivered);
    assert_eq!(
        status_of(&began, earlier.id),
        PromptStatus::Pending,
        "the Prompt queued before it waits for the next Turn"
    );
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}
