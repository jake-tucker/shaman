//! A remote brokered Subagent as a user of the parent's Server reaches it
//! (ADR-0095): found in the parent's tree naming the Remote it lives on, and
//! opened, answered and stopped there through that Server's proxy to the
//! Remote, as its Clients carry every request for a Remote's Session; while
//! the Remote does not answer it cannot be opened and what it asks is set
//! aside, and once it answers again all of it is the user's to act on.

use shaman::protocol::{Decision, SessionError, SessionErrorCode};

use super::standing::{approval, remote_interventions};
use super::*;

#[tokio::test]
async fn a_user_here_opens_answers_and_stops_a_remote_subagent_through_its_remote_across_a_silence()
{
    let mut paired = PairedServers::start("remote-delegation-user", timings()).await;
    let remote = the_remote(&paired).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    let opening = format!("/v1/sessions/{session_id}");

    // Open: the parent's tree names where it lives, and the Remote it names
    // opens it, whose parent is the Session here.
    let tree = tree_until(
        &paired.peer,
        delegating.caller,
        "the parent's tree holds the remote Subagent",
        |tree| {
            tree.subagents
                .iter()
                .any(|entry| entry.session_id == session_id)
        },
    )
    .await;
    let entry = &tree.subagents[0];
    assert_eq!(entry.origin.as_deref(), Some(REMOTE));
    assert_eq!(
        entry.origin_fingerprint.as_deref(),
        Some(remote.fingerprint.as_str())
    );
    let opened = paired
        .peer
        .ask_remote(REMOTE, Method::GET, &opening, None)
        .await;
    assert_eq!(opened.status(), StatusCode::OK);
    let opened: SessionSnapshot = opened.json().await.expect("decode the Subagent");
    let parent = opened
        .session
        .remote_parent
        .expect("it is a Subagent of a Session here");
    assert_eq!(parent.parent_session_id, delegating.caller);
    assert_eq!(parent.peer_fingerprint, paired.peer_fingerprint);
    assert_eq!(parent.subagent_name.as_deref(), Some("Researcher"));

    // What it asks stands beneath the parent here.
    let request = approval();
    provider
        .emit_and_wait_until_observed(ProviderEvent::ApprovalRequested {
            approval: request.clone(),
            tool_activity_id: None,
        })
        .await;
    read_until(
        &paired.peer,
        delegating.caller,
        "the Approval it asks stands beneath the parent",
        |snapshot| !remote_interventions(snapshot).is_empty(),
    )
    .await;

    // Disconnect: while the Remote does not answer, it cannot be opened,
    // what it asks is set aside, and it reads as not answering.
    paired.serving.route_mut().set_online(false).await;
    tree_until(
        &paired.peer,
        delegating.caller,
        "the remote Subagent reads as not answering",
        |tree| tree.subagents.iter().any(|entry| entry.unanswered),
    )
    .await;
    read_until(
        &paired.peer,
        delegating.caller,
        "what it asks is set aside while its Remote does not answer",
        |snapshot| remote_interventions(snapshot).is_empty(),
    )
    .await;
    let unopened = paired
        .peer
        .ask_remote(REMOTE, Method::GET, &opening, None)
        .await;
    assert!(!unopened.status().is_success(), "{:?}", unopened.status());
    let refusal: SessionError = unopened.json().await.expect("decode the refusal");
    assert_eq!(
        refusal.code,
        SessionErrorCode::PairingConnectionFailed,
        "{refusal:?}"
    );

    // It answers again: what it asks stands beneath the parent again, and
    // the user answers it from here.
    paired.serving.route_mut().set_online(true).await;
    read_until(
        &paired.peer,
        delegating.caller,
        "what it asks stands beneath the parent again once its Remote answers",
        |snapshot| !remote_interventions(snapshot).is_empty(),
    )
    .await;
    let decided = paired
        .peer
        .ask_remote(
            REMOTE,
            Method::POST,
            &format!("{opening}/approvals/{}/decision", request.id),
            Some(&serde_json::to_value(Decision::Accept).unwrap()),
        )
        .await;
    assert_eq!(decided.status(), StatusCode::NO_CONTENT);
    let (decided_id, decision) = timeout(PROGRESS_DEADLINE, provider.next_decision())
        .await
        .expect("the user's Decision reaches the Subagent's Provider on the Remote");
    assert_eq!((decided_id, decision), (request.id, Decision::Accept));
    read_until(
        &paired.peer,
        delegating.caller,
        "nothing it asked stands beneath the parent once it is answered",
        |snapshot| remote_interventions(snapshot).is_empty(),
    )
    .await;

    // Stop: the user stops it from here, and the parent is told.
    let interrupt = format!("{opening}/interrupt");
    let (stopped, ()) = tokio::join!(
        paired
            .peer
            .ask_remote(REMOTE, Method::POST, &interrupt, None),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_interrupt())
                .await
                .expect("the user's stop reaches the Subagent's Provider on the Remote")
                .succeed();
        },
    );
    assert!(stopped.status().is_success(), "{:?}", stopped.status());
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("was stopped"), "{report}");
    assert!(
        report.contains(&format!("on the remote \"{REMOTE}\"")),
        "{report}"
    );
    read_until(
        &paired.peer,
        delegating.caller,
        "the stopped stretch's row settles interrupted",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Interrupted)
        },
    )
    .await;
    paired.shutdown().await;
}
