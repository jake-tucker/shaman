//! A promotion ("Steer now") of a queued Prompt is carried out as the
//! admission of a steer made at that moment (#810): under a working Turn
//! that takes a steer its Provider is asked at once, under a Continuation it
//! begins a Turn of its own, and promoting one already a steer changes
//! nothing. Each is held here at the provider-neutral seam; the probe's cases
//! under each scripted adapter are `crate::support::promoted_prompt`'s, and
//! the refusals under a requested Compaction, a Skill Claude takes in no
//! steer and a Worktree recreated under a working Agent stand beside the
//! admissions they mirror.

use crate::session_integration::{
    provider_support::ControlledProvider,
    support::{self, WorkingTurn, create_session, read_session_until, working_turn},
};
use crate::support::{PROGRESS_DEADLINE, queued_at_stop::QUIET};
use shaman::{
    protocol::{
        AdmitPromptRequest, AgentId, AgentIdentity, CreateSessionRequest, InitialPrompt, Prompt,
        PromptDelivery, PromptId, PromptStatus, SessionCatalogChange, SessionListItem,
        SessionSnapshot, SessionSummary, SettleSessionRequest, TurnStatus,
    },
    provider::{ProviderEvent, ProviderSubagentId},
    server::{self, ServerConfig},
};
use tokio::time::timeout;

fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        references: Vec::new(),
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

/// Under the working Turn of a Provider that takes no steer, as an ACP
/// Provider does (ADR 0087), a promotion is refused with what the reader is
/// told, the Prompt stays queued and its Provider is asked nothing; it begins
/// the next Turn as any queued Prompt does.
#[tokio::test]
async fn a_promotion_under_a_turn_whose_provider_takes_no_steer_is_refused_and_stays_queued() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "promotion-unsteerable").await;
    fixture.runtime.withdraw_steer();
    let queued = queue(&fixture, "B queued behind A").await;

    let descriptor = fixture.server.descriptor();
    let refused = fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts/{}/promote",
            descriptor.base_url, fixture.session_id, queued.id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("promote the queued Prompt");

    assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
    let error: shaman::protocol::SessionError = refused.json().await.unwrap();
    assert_eq!(error.message, server::STEER_UNSUPPORTED_MESSAGE);
    tokio::time::sleep(QUIET).await;
    assert!(
        fixture.provider_session.try_next_steer().is_none(),
        "its Provider is asked nothing"
    );
    let snapshot = read_until(&fixture, "the Prompt is read", |_| true).await;
    let read = snapshot
        .prompts
        .iter()
        .find(|read| read.id == queued.id)
        .expect("the Session holds the Prompt");
    assert_eq!(
        (read.delivery, read.status),
        (PromptDelivery::Queue, PromptStatus::Pending),
        "it stays queued"
    );

    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let next = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_turn())
        .await
        .expect("the queued Prompt begins the next Turn");
    assert_eq!(next.prompt(), "B queued behind A");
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

/// A Prompt promoted while a later-ordered steer is on its way to the
/// Provider is steered after it, and neither is sent twice: the steer the
/// Provider took is recorded delivered whatever its order, so a later steer
/// reaches the Provider as itself.
#[tokio::test]
async fn an_older_prompt_promoted_while_a_later_steer_is_in_flight_is_steered_after_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "promotion-behind-in-flight").await;
    let older = queue(&fixture, "D queued first").await;
    let later = queue(&fixture, "B queued next").await;

    promote(&fixture, later.id).await;
    let in_flight = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the Provider is asked to steer with B");
    assert_eq!(in_flight.prompt(), "B queued next");
    promote(&fixture, older.id).await;
    in_flight.succeed();

    let steered = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the Provider is asked to steer with D once B is taken");
    assert_eq!(steered.prompt(), "D queued first", "B is not sent again");
    steered.succeed();
    read_until(&fixture, "both are delivered", |snapshot| {
        status_of(snapshot, later.id) == PromptStatus::Delivered
            && status_of(snapshot, older.id) == PromptStatus::Delivered
    })
    .await;

    let descriptor = fixture.server.descriptor();
    let third = prompt("E steered after both");
    fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/prompts",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .json(&AdmitPromptRequest {
            prompt: third.clone(),
            delivery: PromptDelivery::Steer,
        })
        .send()
        .await
        .expect("steer the working Turn")
        .error_for_status()
        .expect("the steer is admitted");
    let steered = timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("a later steer reaches the Provider");
    assert_eq!(steered.prompt(), "E steered after both", "as itself");
    steered.succeed();
    read_until(&fixture, "the later steer is delivered", |snapshot| {
        status_of(snapshot, third.id) == PromptStatus::Delivered
    })
    .await;
    tokio::time::sleep(QUIET).await;
    assert!(
        fixture.provider_session.try_next_steer().is_none(),
        "no Prompt is sent twice"
    );
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// With no Turn at all, a Prompt queued while its Provider is still
/// starting was owed a Turn of its own as it was admitted; promoted, it
/// still begins exactly one. This holds that the promotion of such a Prompt
/// breaks nothing, as it held at the base too. It does not tell whether a
/// second start is asked for (the actor drops one for a Prompt delivered),
/// nor whether the first stamp stands, which A's earlier stamp hides here:
/// `sessions::prompts::promotion_tests` holds both, and
/// `a_queued_prompt_owed_no_turn_promoted_on_an_idle_session_begins_one` a
/// Prompt owed none.
#[tokio::test]
async fn a_prompt_already_owed_a_turn_promoted_with_no_turn_begins_exactly_one() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let (runtime, mut provider) = ControlledProvider::new();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "promotion-with-no-turn").expect("configure server"),
        runtime,
    )
    .await
    .expect("spawn server");
    let descriptor = server.descriptor().clone();
    let created = create_session(
        &descriptor,
        &CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: prompt("A while the Provider starts"),
            approval_posture: None,
        },
    )
    .await;
    let session_id = created.session.id;
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider is starting");
    let http = crate::support::loopback_client();
    let queued = prompt("B queued with no Turn");
    http.post(format!(
        "{}/v1/sessions/{session_id}/prompts",
        descriptor.base_url
    ))
    .bearer_auth(&descriptor.token)
    .json(&AdmitPromptRequest {
        prompt: queued.clone(),
        delivery: PromptDelivery::Queue,
    })
    .send()
    .await
    .expect("queue a Prompt")
    .error_for_status()
    .expect("the Prompt is admitted");
    let before = support::read_session(&descriptor, session_id).await;
    assert!(before.turns.is_empty(), "no Turn runs yet");
    let working_since = before.session.working_since;

    let promoted = http
        .post(format!(
            "{}/v1/sessions/{session_id}/prompts/{}/promote",
            descriptor.base_url, queued.id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("promote the Prompt")
        .error_for_status()
        .expect("the Prompt is promoted")
        .json::<Prompt>()
        .await
        .expect("decode the promoted Prompt");
    assert_eq!(promoted.delivery, PromptDelivery::Steer);
    assert_eq!(
        support::read_session(&descriptor, session_id)
            .await
            .session
            .working_since,
        working_since,
        "the Session Works from the first admission, not from the promotion"
    );

    let mut connected = start.succeed(AgentIdentity {
        agent: AgentId::new("controlled-agent"),
        selection: support::hosted_selection("controlled", "test"),
    });
    for text in ["A while the Provider starts", "B queued with no Turn"] {
        let turn = timeout(PROGRESS_DEADLINE, connected.next_turn())
            .await
            .unwrap_or_else(|_| panic!("{text} begins a Turn"));
        assert_eq!(turn.prompt(), text);
        turn.succeed();
        connected
            .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
            .await;
    }
    let settled = support::read_session_until(
        &http,
        &descriptor,
        session_id,
        "both Turns settle",
        |snapshot| snapshot.turns.len() == 2 && snapshot.session.working_since.is_none(),
    )
    .await;
    assert_eq!(settled.turns[1].prompt_id, Some(queued.id));
    tokio::time::sleep(QUIET).await;
    assert!(
        connected.try_next_turn().is_none(),
        "B begins exactly one Turn"
    );
    assert!(connected.try_next_steer().is_none(), "and steers none");
    drop(connected);
    server.shutdown().await.expect("shut down server");
}

/// A promotion brings back a Session the user had set aside while it
/// worked, announced to the catalog and read in the listing, as the
/// admission of a steer does.
#[tokio::test]
async fn a_promotion_brings_back_a_session_set_aside() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut fixture = working_turn(state_dir.path(), "promotion-brings-back").await;
    let queued = queue(&fixture, "B promoted in a Session set aside").await;
    let descriptor = fixture.server.descriptor().clone();
    let settled = fixture
        .client
        .post(format!(
            "{}/v1/sessions/{}/settlement",
            descriptor.base_url, fixture.session_id
        ))
        .bearer_auth(&descriptor.token)
        .json(&SettleSessionRequest { settled: true })
        .send()
        .await
        .expect("set the Session aside")
        .error_for_status()
        .expect("the Session is set aside")
        .json::<SessionSummary>()
        .await
        .expect("decode the summary");
    assert!(settled.settled_at.is_some());
    let mut catalog = crate::support::open_catalog_stream(&descriptor).await;

    promote(&fixture, queued.id).await;
    crate::support::next_catalog_change_matching(&mut catalog, |change| {
        *change
            == SessionCatalogChange::SettlementChanged {
                session_id: fixture.session_id,
                settled_at: None,
            }
    })
    .await;
    let listed = fixture
        .client
        .get(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("list Sessions")
        .error_for_status()
        .expect("the listing answers")
        .json::<Vec<SessionListItem>>()
        .await
        .expect("decode the listing")
        .into_iter()
        .find(|item| item.id() == fixture.session_id)
        .expect("the Session is listed");
    assert_eq!(
        listed.settled_at(),
        None,
        "the promotion brought the Session back"
    );
    timeout(PROGRESS_DEADLINE, fixture.provider_session.next_steer())
        .await
        .expect("the promoted Prompt steers")
        .succeed();
    drop(fixture.provider_session);
    fixture.server.shutdown().await.expect("shut down server");
}

/// A queued Prompt on an idle Session that is owed no Turn — the retry a
/// rejected Agent Selection restores queued — begins exactly one Turn of its
/// own when promoted, as a steer admitted then would.
#[tokio::test]
async fn a_queued_prompt_owed_no_turn_promoted_on_an_idle_session_begins_one() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let (runtime, mut provider) = ControlledProvider::new();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "promotion-idle-retry").expect("configure server"),
        runtime,
    )
    .await
    .expect("spawn server");
    let descriptor = server.descriptor().clone();
    let selection = support::hosted_selection("controlled", "unavailable-model");
    let created = create_session(
        &descriptor,
        &CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection.clone()),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: prompt("Retry me"),
            approval_posture: None,
        },
    )
    .await;
    let session_id = created.session.id;
    let mut connected = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider starts")
        .succeed(AgentIdentity {
            agent: AgentId::new("controlled-agent"),
            selection,
        });
    timeout(PROGRESS_DEADLINE, connected.next_turn())
        .await
        .expect("the first Turn reaches the Provider")
        .reject_selection("selected Model is unavailable");
    let http = crate::support::loopback_client();
    let idle = support::read_session_until(
        &http,
        &descriptor,
        session_id,
        "the retry waits queued on the idle Session",
        |snapshot| {
            snapshot.session.working_since.is_none()
                && snapshot.prompts.iter().any(|prompt| {
                    prompt.status == PromptStatus::Pending
                        && prompt.delivery == PromptDelivery::Queue
                })
        },
    )
    .await;
    let retry = idle
        .prompts
        .iter()
        .find(|prompt| prompt.status == PromptStatus::Pending)
        .expect("the retry waits")
        .id;
    tokio::time::sleep(QUIET).await;
    assert!(
        connected.try_next_turn().is_none(),
        "the retry waits for the reader"
    );

    let promoted = http
        .post(format!(
            "{}/v1/sessions/{session_id}/prompts/{retry}/promote",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("promote the retry")
        .error_for_status()
        .expect("the retry is promoted")
        .json::<Prompt>()
        .await
        .expect("decode the promoted Prompt");
    assert_eq!(promoted.delivery, PromptDelivery::Steer);
    let turn = timeout(PROGRESS_DEADLINE, connected.next_turn())
        .await
        .expect("the promoted retry begins a Turn of its own");
    assert_eq!(turn.prompt(), "Retry me");
    turn.succeed();
    connected
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let settled = support::read_session_until(
        &http,
        &descriptor,
        session_id,
        "the retry's Turn settles",
        |snapshot| snapshot.turns.len() == 2 && snapshot.session.working_since.is_none(),
    )
    .await;
    assert_eq!(settled.turns[1].prompt_id, Some(retry));
    tokio::time::sleep(QUIET).await;
    assert!(
        connected.try_next_turn().is_none(),
        "it begins exactly one Turn"
    );
    drop(connected);
    server.shutdown().await.expect("shut down server");
}

/// A Prompt owed a Turn of its own — queued while no Turn ran, the Provider
/// still starting — that is promoted once another's Turn works and takes a
/// steer is bound to that Turn and steers it at once, as a steer admitted
/// then would: delivered into it, beginning no Turn of its own, and sent to
/// the Provider once, the start its admission asked for coming to nothing.
#[tokio::test]
async fn a_prompt_owed_a_turn_promoted_under_a_working_turn_steers_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let (runtime, mut provider) = ControlledProvider::new();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "promotion-owed-under-working")
            .expect("configure server"),
        runtime,
    )
    .await
    .expect("spawn server");
    let descriptor = server.descriptor().clone();
    let created = create_session(
        &descriptor,
        &CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: prompt("E begins the working Turn"),
            approval_posture: None,
        },
    )
    .await;
    let session_id = created.session.id;
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Provider is starting");
    let http = crate::support::loopback_client();
    let queued = prompt("B queued while no Turn ran");
    http.post(format!(
        "{}/v1/sessions/{session_id}/prompts",
        descriptor.base_url
    ))
    .bearer_auth(&descriptor.token)
    .json(&AdmitPromptRequest {
        prompt: queued.clone(),
        delivery: PromptDelivery::Queue,
    })
    .send()
    .await
    .expect("queue a Prompt")
    .error_for_status()
    .expect("the Prompt is admitted");
    assert!(
        support::read_session(&descriptor, session_id)
            .await
            .turns
            .is_empty(),
        "B is queued while no Turn runs, so it is owed one"
    );

    let mut connected = start.succeed(AgentIdentity {
        agent: AgentId::new("controlled-agent"),
        selection: support::hosted_selection("controlled", "test"),
    });
    let first = timeout(PROGRESS_DEADLINE, connected.next_turn())
        .await
        .expect("E's Turn begins");
    assert_eq!(first.prompt(), "E begins the working Turn");
    first.succeed();
    let working = support::read_session_until(
        &http,
        &descriptor,
        session_id,
        "E's Turn works and B still waits",
        |snapshot| {
            snapshot.turns.len() == 1
                && snapshot.turns[0].status == TurnStatus::Active
                && status_of(snapshot, queued.id) == PromptStatus::Pending
        },
    )
    .await;
    let working_turn = working.turns[0].id;

    let promoted = http
        .post(format!(
            "{}/v1/sessions/{session_id}/prompts/{}/promote",
            descriptor.base_url, queued.id
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("promote B")
        .error_for_status()
        .expect("B is promoted")
        .json::<Prompt>()
        .await
        .expect("decode the promoted Prompt");
    assert_eq!(promoted.delivery, PromptDelivery::Steer);
    let steer = timeout(PROGRESS_DEADLINE, connected.next_steer())
        .await
        .expect("the Provider is asked to steer E's Turn with B at once");
    assert_eq!(steer.prompt(), "B queued while no Turn ran");
    steer.succeed();
    let delivered = support::read_session_until(
        &http,
        &descriptor,
        session_id,
        "B is delivered into E's Turn",
        |snapshot| status_of(snapshot, queued.id) == PromptStatus::Delivered,
    )
    .await;
    assert!(
        delivered.messages.iter().any(|message| {
            message.turn_id == working_turn && message.content == "B queued while no Turn ran"
        }),
        "B stands in E's Turn"
    );

    connected
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let settled = support::read_session_until(
        &http,
        &descriptor,
        session_id,
        "E's Turn settles and nothing is left working",
        |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
                && snapshot.session.working_since.is_none()
        },
    )
    .await;
    assert_eq!(settled.turns.len(), 1, "B begins no Turn of its own");
    tokio::time::sleep(QUIET).await;
    assert!(
        connected.try_next_turn().is_none(),
        "the start B's admission asked for comes to nothing"
    );
    assert!(connected.try_next_steer().is_none(), "B is sent once");
    drop(connected);
    server.shutdown().await.expect("shut down server");
}
