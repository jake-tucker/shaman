//! `POST /v1/sessions/{session_id}/delegations`: more work for a remote
//! brokered Subagent from its owning Peer's Agents — a resume of one idle, a
//! steer into its Turn at work, or a Delegation queued behind that work —
//! delivered once however many times the Peer retries it.

use shaman::protocol::{ActId, BrokeredDelegationOutcome, SendBrokeredDelegationResponse};

use super::*;

#[tokio::test]
async fn a_delegation_resumes_an_idle_subagent_once_however_often_it_is_retried() {
    let mut paired = PairedServers::start("remote-delegate-resume", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;

    let act = ActId::new();
    let request = delegation(act, "Now the tests.", "steer");
    let response = delegate(&paired.peer, session_id, &request).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{:?}",
        response.text().await
    );
    let answer: SendBrokeredDelegationResponse = delegate(&paired.peer, session_id, &request)
        .await
        .json()
        .await
        .expect("decode the retry's answer");
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the Delegation resumes the Subagent");
    assert_eq!(
        turn.prompt(),
        delegated(&peer_name(&paired).await, "Now the tests.")
    );
    turn.succeed();
    assert_eq!(answer.delivered, BrokeredDelegationOutcome::Resumed);
    let snapshot = read_session(&paired.serving, session_id).await;
    assert_eq!(
        snapshot.turns.len(),
        2,
        "a retry delivers it no second time"
    );
    assert_eq!(answer.turn_id, Some(snapshot.turns[1].id));

    paired.shutdown().await;
}

#[tokio::test]
async fn a_delegation_steers_the_turn_at_work_or_queues_behind_it() {
    let mut paired = PairedServers::start("remote-delegate-steer", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    let first_turn = read_session(&paired.serving, session_id).await.turns[0].id;

    let sent = delegation(ActId::new(), "Also the docs.", "steer");
    let (answer, ()) = tokio::join!(delegate(&paired.peer, session_id, &sent), async {
        let steer = timeout(PROGRESS_DEADLINE, provider.next_steer())
            .await
            .expect("the Delegation steers the Turn at work");
        steer.succeed();
    });
    let answer: SendBrokeredDelegationResponse =
        answer.json().await.expect("decode the steer's answer");
    assert_eq!(answer.delivered, BrokeredDelegationOutcome::Steered);
    assert_eq!(answer.turn_id, Some(first_turn));

    let queued: SendBrokeredDelegationResponse = delegate(
        &paired.peer,
        session_id,
        &delegation(ActId::new(), "Then the changelog.", "queue"),
    )
    .await
    .json()
    .await
    .expect("decode the queued answer");
    assert_eq!(queued.delivered, BrokeredDelegationOutcome::Queued);
    assert_eq!(queued.turn_id, None, "a queued Delegation has no Turn yet");
    read_until(&paired.serving, session_id, "it waits queued", |snapshot| {
        snapshot.queued_delegations == 1
    })
    .await;

    paired.shutdown().await;
}

#[tokio::test]
async fn another_peer_sends_no_work_to_a_subagent_it_does_not_own() {
    let mut paired = PairedServers::start("remote-delegate-owner", timings()).await;
    let (session_id, _provider) = working_subagent(&mut paired).await;
    let (other, _) = paired
        .another_peer("remote-delegate-owner", timings())
        .await;
    assert_eq!(
        refused_with(
            delegate(
                &other,
                session_id,
                &delegation(ActId::new(), "Stop that.", "queue")
            )
            .await
        )
        .await,
        (StatusCode::FORBIDDEN, SessionErrorCode::NotOwningPeer),
    );
    other.shutdown().await;
    paired.shutdown().await;
}

#[tokio::test]
async fn retries_of_one_delegation_racing_each_other_deliver_it_once() {
    let mut paired = PairedServers::start("remote-delegate-race", timings()).await;
    let (session_id, mut provider) = working_subagent(&mut paired).await;
    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;

    let request = delegation(ActId::new(), "Now the tests.", "steer");
    let (first, second, ()) = tokio::join!(
        delegate(&paired.peer, session_id, &request),
        delegate(&paired.peer, session_id, &request),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_turn())
                .await
                .expect("the Delegation resumes the Subagent")
                .succeed();
        }
    );
    let first: SendBrokeredDelegationResponse = first.json().await.expect("decode the answer");
    let second: SendBrokeredDelegationResponse = second.json().await.expect("decode the answer");
    assert_eq!(first, second, "both arrivals are answered alike");
    assert_eq!(
        read_session(&paired.serving, session_id).await.turns.len(),
        2,
        "and it was delivered once"
    );

    paired.shutdown().await;
}

#[tokio::test]
async fn the_peers_concurrency_cap_holds_a_resume_and_a_queued_delegations_turn_coming() {
    use shaman::protocol::{BrokeredSubagentEvent, SubagentReportOutcome, SubagentStretch};

    let mut paired = PairedServers::start("remote-delegate-capped", timings()).await;
    let root = SessionId::new();
    let workspace = paired.serving.workspace().to_owned();
    let first = SessionId::new();
    spawned(
        &paired.peer,
        &spawn_request(first, SessionId::new(), root, &workspace),
    )
    .await;
    let (first_provider, _) = run_spawned(&mut paired.serving.provider).await;
    let second = SessionId::new();
    spawned(
        &paired.peer,
        &spawn_request(second, SessionId::new(), root, &workspace),
    )
    .await;
    let (_second_provider, _) = run_spawned(&mut paired.serving.provider).await;

    // The Peer lowers its cap to one Subagent at work in its tree, with two
    // at work here: what is queued behind the first cannot begin as it ends.
    let mut queued = delegation(ActId::new(), "Then the changelog.", "queue");
    queued["origin_max_concurrent"] = json!(1);
    let queued: SendBrokeredDelegationResponse = delegate(&paired.peer, first, &queued)
        .await
        .json()
        .await
        .expect("decode the queued answer");
    assert_eq!(queued.delivered, BrokeredDelegationOutcome::Queued);
    let followed = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::GET,
            &format!("/v1/sessions/{first}/brokered-events"),
            None,
        )
        .await;
    use eventsource_stream::Eventsource;
    use futures_util::StreamExt;
    let mut events = followed.bytes_stream().eventsource();
    complete(&first_provider).await;
    let dropped = timeout(PROGRESS_DEADLINE, async {
        loop {
            let event = events
                .next()
                .await
                .expect("the stream stays open")
                .expect("the event reads");
            let Ok(event) =
                serde_json::from_str::<shaman::protocol::SequencedBrokeredEvent>(&event.data)
            else {
                continue;
            };
            if let BrokeredSubagentEvent::SubagentReport {
                stretch: SubagentStretch::Unbegun,
                outcome,
                dropped_queued_delegations,
                ..
            } = event.event
            {
                return (outcome, dropped_queued_delegations);
            }
        }
    })
    .await
    .expect("the Delegation that could not begin is reported standing alone");
    assert_eq!(dropped, (SubagentReportOutcome::Failed, 1));
    drop(events);

    let mut resumed = delegation(ActId::new(), "Now the tests.", "steer");
    resumed["origin_max_concurrent"] = json!(1);
    assert_eq!(
        refused_with(delegate(&paired.peer, first, &resumed).await).await,
        (StatusCode::CONFLICT, SessionErrorCode::SubagentCapReached),
        "nor may it be resumed while the other works"
    );

    paired.shutdown().await;
}
