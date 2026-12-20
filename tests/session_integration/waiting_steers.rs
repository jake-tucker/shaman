//! Steers a completed Turn left waiting, held at the Provider-neutral seam
//! where a Continuation comes between that Turn and the next (ADR 0087): the
//! first waiting begins the next Turn, and the rest steer it, in the order
//! written, a steer written while the Continuation runs among them. The
//! cases under each scripted adapter are `crate::support::waiting_steer`'s.

use crate::session_integration::support::{
    WorkingTurn, read_session_until, working_turn, working_turn_owing,
};
use crate::support::PROGRESS_DEADLINE;
use shaman::{
    protocol::{
        AdmitPromptRequest, InitialPrompt, Prompt, PromptDelivery, PromptId, PromptStatus,
        SessionSnapshot, SkillId, SkillInvocation, TextSpan, TurnStatus,
    },
    provider::ProviderEvent,
};
use tokio::time::timeout;

async fn steer(fixture: &WorkingTurn, text: &str) -> Prompt {
    steer_binding(fixture, text, Vec::new()).await
}

/// Queues `text` behind the working Turn.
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
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: text.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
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

/// Sends `text` to steer, binding `skill_invocations`.
async fn steer_binding(
    fixture: &WorkingTurn,
    text: &str,
    skill_invocations: Vec<SkillInvocation>,
) -> Prompt {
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
                references: Vec::new(),
                skill_invocations,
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

/// A steer reaching the working Turn of a Provider that takes none, from a
/// Peer that offers steering every Provider or by a race (ADR 0087), is never
/// handed to it: it waits, marked refused, with no Error in the Turn, and
/// begins the next Turn once this one completes.
#[tokio::test]
async fn a_steer_reaching_a_turn_whose_provider_takes_none_waits_without_an_error() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "waiting-steers-unsteerable").await;
    fixture.runtime.withdraw_steer();
    let first_turn = read_until(&fixture, "the first Turn works", |s| {
        s.turns.first().is_some_and(|turn| turn.agent.is_some())
    })
    .await
    .turns[0]
        .id;

    let held = steer(&fixture, "B written while A works").await;

    let waiting = read_until(&fixture, "the steer is held", |s| {
        s.prompts
            .iter()
            .any(|prompt| prompt.id == held.id && prompt.refused_in == Some(first_turn))
    })
    .await;
    assert!(
        !waiting
            .activities
            .iter()
            .any(|activity| matches!(activity, shaman::protocol::Activity::Error { .. })),
        "nothing went wrong, so no Error stands"
    );
    assert!(
        fixture.provider_session.try_next_steer().is_none(),
        "its Provider is asked nothing"
    );
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let next = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the waiting steer begins the next Turn");
    assert_eq!(next.prompt(), held.text);
    next.succeed();
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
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

/// Two steers refused as the working Turn completes, and its Provider's own
/// loop resumes at once, as above; while that Continuation is being stopped
/// to make way for the first waiting steer, the reader sends a steer binding
/// a Skill, which keeps a Turn of its own. The first waiting steer still
/// begins the next Turn and the second steers it; the Skill's steer begins
/// the Turn after; and nothing is left owed with no one to deliver it.
#[tokio::test]
async fn a_skill_steer_written_during_a_continuation_begins_its_own_turn_after_the_carried_steers()
{
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "waiting-steers-skill-continuation").await;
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
    read_until(&fixture, "a Continuation runs", |s| {
        s.turns.len() == 2 && s.turns[1].prompt_id.is_none()
    })
    .await;
    let skilled = steer_binding(
        &fixture,
        "$review K, a Skill's steer",
        vec![SkillInvocation {
            skill_id: SkillId::new("safe-review-id"),
            name: "review".to_owned(),
            scope: Some("Workspace".to_owned()),
            span: TextSpan { start: 0, end: 7 },
        }],
    )
    .await;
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
        "the first waiting begins the next Turn, ahead of the Skill's steer"
    );
    next.succeed();
    let steered = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("S2 steers the next Turn");
    assert_eq!(steered.prompt(), s2.text);
    steered.succeed();
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let after = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the Skill's steer begins the Turn after");
    assert_eq!(after.prompt(), skilled.text);
    after.succeed();
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let settled = read_until(&fixture, "every Turn owed settles", |s| {
        s.turns.len() == 4 && s.session.working_since.is_none()
    })
    .await;
    assert_eq!(settled.turns[2].prompt_id, Some(s1.id));
    assert_eq!(settled.turns[3].prompt_id, Some(skilled.id));
    assert!(
        settled
            .prompts
            .iter()
            .all(|prompt| prompt.status == PromptStatus::Delivered),
        "nothing is left owed: {:?}",
        settled.prompts
    );
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// The Skill bound by `text` from the fixture's catalog, at its head.
fn review(text: &str) -> Vec<SkillInvocation> {
    assert!(text.starts_with("$review"));
    vec![SkillInvocation {
        skill_id: SkillId::new("safe-review-id"),
        name: "review".to_owned(),
        scope: Some("Workspace".to_owned()),
        span: TextSpan { start: 0, end: 7 },
    }]
}

/// Holds the gap a completed Turn leaves before the Turn its first waiting
/// steer begins: the steer binds a Skill, refused as the Turn works, and the
/// Skill Catalog it is checked against as its Turn starts is stale, its
/// discovery held, so the start waits on it. Answers the release of that
/// discovery and the steer.
async fn held_in_the_gap(fixture: &mut WorkingTurn) -> (tokio::sync::oneshot::Sender<()>, Prompt) {
    held_in_the_gap_after(fixture, 1).await
}

/// [`held_in_the_gap`] where the first Turn is the `turn`th the Session has.
async fn held_in_the_gap_after(
    fixture: &mut WorkingTurn,
    turns: usize,
) -> (tokio::sync::oneshot::Sender<()>, Prompt) {
    let text = "$review O, owed the next Turn";
    let waiting = steer_binding(fixture, text, review(text)).await;
    timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the steer is offered to the working Turn")
        .fail("not now");
    read_until(fixture, "the steer is refused", |s| {
        s.prompts
            .iter()
            .any(|prompt| prompt.id == waiting.id && prompt.refused_in.is_some())
    })
    .await;
    let release = fixture.runtime.block_next_skill_discovery();
    fixture.runtime.invalidate_skill_catalog();
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_until(fixture, "the Session works on, owed the next Turn", |s| {
        s.turns.len() == turns
            && s.turns[turns - 1].status == TurnStatus::Completed
            && s.session.working_since.is_some()
    })
    .await;
    (release, waiting)
}

/// An interrupt between a completed Turn and the Turn its waiting steer was
/// owed answers as stopping work, naming no Prompt for whoever interrupted,
/// and withdraws the steer to its writer (ADR 0087).
#[tokio::test]
async fn an_interrupt_in_the_gap_answers_as_stopping_work_and_names_no_prompt() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "waiting-steers-gap-interrupt").await;
    let (release, waiting) = held_in_the_gap(&mut fixture).await;

    let descriptor = fixture.server.descriptor();
    let answered = fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/interrupt",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("interrupt the Session");
    assert_eq!(answered.status(), reqwest::StatusCode::NO_CONTENT);
    assert!(
        answered.bytes().await.expect("read the answer").is_empty(),
        "it names no Prompt"
    );
    let stopped = read_until(&fixture, "the steer is withdrawn", |s| {
        s.session.working_since.is_none()
    })
    .await;
    let read = stopped
        .prompts
        .iter()
        .find(|prompt| prompt.id == waiting.id)
        .expect("the Session holds the steer");
    assert_eq!(
        read.withdrawal,
        Some(shaman::protocol::PromptWithdrawal::TurnEndedFirst {
            turn_id: stopped.turns[0].id
        })
    );
    let _ = release.send(());
    tokio::time::sleep(crate::support::queued_at_stop::QUIET).await;
    assert!(
        fixture.provider_session.try_next_turn().is_none(),
        "no Turn begins for it"
    );
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// A Prompt owed a Turn of its own that is older than the steers a completed
/// Turn left waiting, sent while the Session's first Turn was starting, does
/// not take the interrupt in the gap from them: the interrupt reads what the
/// actor would begin next, the carried steer, withdraws every carried steer
/// to its writer naming no Prompt, and the older Prompt then begins the next
/// Turn (ADR 0087).
#[tokio::test]
async fn an_interrupt_in_the_gap_withdraws_the_carried_steers_and_an_older_prompt_owed_a_turn_begins_next()
 {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let (mut fixture, older) = working_turn_owing(
        state_dir.path(),
        "waiting-steers-gap-older-owed",
        "B sent while the first Turn starts",
    )
    .await;
    let (release, waiting) = held_in_the_gap(&mut fixture).await;

    let descriptor = fixture.server.descriptor();
    let answered = fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/interrupt",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("interrupt the Session");
    assert_eq!(
        answered.status(),
        reqwest::StatusCode::NO_CONTENT,
        "it names no Prompt, the older among them"
    );
    let stopped = read_until(&fixture, "the carried steer is withdrawn", |s| {
        s.prompts
            .iter()
            .any(|prompt| prompt.id == waiting.id && prompt.status == PromptStatus::Cancelled)
    })
    .await;
    let read = |id: PromptId| {
        stopped
            .prompts
            .iter()
            .find(|prompt| prompt.id == id)
            .expect("the Session holds the Prompt")
            .clone()
    };
    assert_eq!(
        read(waiting.id).withdrawal,
        Some(shaman::protocol::PromptWithdrawal::TurnEndedFirst {
            turn_id: stopped.turns[0].id
        })
    );
    assert_eq!(read(older.id).status, PromptStatus::Pending);
    let _ = release.send(());
    let next = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the older Prompt begins the next Turn");
    assert_eq!(next.prompt(), older.text);
    next.succeed();
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// Steers a completed Turn left waiting while a native Subagent's late
/// output opens a Continuation: the actor settles that Continuation to make
/// way, the first waiting begins the next Turn, ahead of the Prompt the
/// actor holds for the queue's path, and the second steers it; the queued
/// Prompt begins the Turn after.
#[tokio::test]
async fn steers_carried_past_a_late_output_continuation_begin_and_steer_the_next_turn() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "waiting-steers-late-output").await;
    let queued = queue(&fixture, "Q queued behind the working Turn").await;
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
        s.prompts
            .iter()
            .filter(|prompt| prompt.refused_in.is_some())
            .count()
            == 2
    })
    .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: shaman::provider::ProviderSubagentId::new("task-1"),
            name: "Explore".to_owned(),
            description: "Map the provider seams".to_owned(),
            delegation: None,
        })
        .await;
    // The Turn completes, and output owed to its Subagent opens a
    // Continuation before the waiting steer's Turn can begin.
    fixture.provider_session.emit(ProviderEvent::TurnCompleted);
    fixture
        .provider_session
        .emit(ProviderEvent::AgentMessageStarted);

    let next = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the next Turn begins");
    assert_eq!(next.prompt(), s1.text, "the first waiting begins it");
    next.succeed();
    let steered = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("S2 steers it");
    assert_eq!(steered.prompt(), s2.text);
    steered.succeed();
    let began = read_until(&fixture, "S2 is taken by S1's Turn", |s| {
        s.prompts
            .iter()
            .any(|prompt| prompt.id == s2.id && prompt.taken.is_some())
    })
    .await;
    assert_eq!(began.turns.len(), 3, "{:?}", began.turns);
    assert_eq!(
        began.turns[1].prompt_id, None,
        "a Continuation came between"
    );
    assert_eq!(began.turns[1].status, TurnStatus::Completed);
    assert_eq!(began.turns[2].prompt_id, Some(s1.id));
    assert_eq!(
        began
            .prompts
            .iter()
            .find(|prompt| prompt.id == s2.id)
            .and_then(|prompt| prompt.taken)
            .map(|taken| taken.turn_id),
        Some(began.turns[2].id)
    );
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let after = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the queued Prompt begins the Turn after");
    assert_eq!(after.prompt(), queued.text);
    after.succeed();
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}
