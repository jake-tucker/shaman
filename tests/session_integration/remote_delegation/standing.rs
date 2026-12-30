//! What a remote brokered Subagent's work rolls up into the Session that
//! spawned it, and what becomes of that while its Remote does not answer:
//! what waits on the user there stands beneath the parent, naming the
//! Remote, until the Remote stops answering, when it is set aside, nothing
//! is reported, and the Subagent reads as not answering — and all of it
//! comes back, its Reports with it, once the Remote answers again.

use shaman::protocol::{Approval, ApprovalId, ApprovalSubject, SubagentInterventions};
use shaman::provider::{ProviderWatchId, ProviderWatchOutcome};

use super::*;
use crate::session_integration::subagent_tree::open_tree;

/// An Approval to run the project's tests.
pub(super) fn approval() -> Approval {
    Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::Command {
            command: "cargo nextest run".into(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: Some("Run the project tests".into()),
    }
}

/// What waits beneath `snapshot`'s Session on the Remote.
pub(super) fn remote_interventions(snapshot: &SessionSnapshot) -> Vec<&SubagentInterventions> {
    snapshot
        .subagent_interventions
        .iter()
        .filter(|entry| entry.origin.is_some() && entry.is_open())
        .collect()
}

#[tokio::test]
async fn what_waits_on_the_remote_stands_beneath_the_parent_until_the_remote_stops_answering() {
    let mut paired = PairedServers::start("remote-delegation-interventions", timings()).await;
    let remote = the_remote(&paired).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    let request = approval();
    provider
        .emit_and_wait_until_observed(ProviderEvent::ApprovalRequested {
            approval: request.clone(),
            tool_activity_id: None,
        })
        .await;
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the Approval waiting on the Remote stands beneath the parent",
        |snapshot| !remote_interventions(snapshot).is_empty(),
    )
    .await;
    let [entry] = remote_interventions(&parent)[..] else {
        unreachable!()
    };
    assert_eq!(entry.session_id, session_id);
    assert_eq!(entry.via_session_id, session_id);
    assert_eq!(entry.origin.as_deref(), Some(REMOTE));
    assert_eq!(entry.via_origin.as_deref(), Some(REMOTE));
    assert_eq!(
        entry.origin_fingerprint.as_deref(),
        Some(remote.fingerprint.as_str())
    );
    assert_eq!(entry.pending_approvals, [request.id]);

    paired.serving.route_mut().set_online(false).await;
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "what waits on a Remote not answering is set aside from the parent",
        |snapshot| remote_interventions(snapshot).is_empty(),
    )
    .await;
    assert!(
        parent.session.working_since.is_some(),
        "the parent works on while its remote Subagent is not heard"
    );
    let tree = tree_until(
        &paired.peer,
        delegating.caller,
        "the remote Subagent reads as not answering",
        |tree| tree.subagents.iter().any(|entry| entry.unanswered),
    )
    .await;
    assert_eq!(tree.subagents[0].session_id, session_id);

    paired.serving.route_mut().set_online(true).await;
    read_until(
        &paired.peer,
        delegating.caller,
        "what waits on the Remote stands beneath the parent again once it answers",
        |snapshot| !remote_interventions(snapshot).is_empty(),
    )
    .await;
    tree_until(
        &paired.peer,
        delegating.caller,
        "the remote Subagent reads as answering again",
        |tree| tree.subagents.iter().all(|entry| !entry.unanswered),
    )
    .await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_stretch_settling_while_the_remote_is_not_heard_is_reported_once_it_answers_and_not_before()
 {
    let mut paired = PairedServers::start("remote-delegation-unreachable", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;

    paired.serving.route_mut().set_online(false).await;
    write_agent_message(&provider, "Mapped while unheard.").await;
    complete(&provider).await;
    assert!(
        timeout(
            std::time::Duration::from_millis(300),
            delegating.caller_provider.next_steer()
        )
        .await
        .is_err(),
        "nothing is reported of a Remote not answering"
    );
    let waited = delegating
        .client
        .wait_subagents(json!({ "ids": [session_id], "timeout_seconds": 10 }))
        .await;
    assert_eq!(waited["timed_out"], json!(true), "{waited}");
    assert_eq!(waited["unreachable"], json!([session_id]), "{waited}");
    let read = timeout(
        std::time::Duration::from_secs(1),
        delegating.client.read_subagent(session_id),
    )
    .await
    .expect("a Remote not answering is read as it last stood, at once");
    assert_eq!(read["status"], json!("working"), "{read}");
    assert_eq!(read["origin"], json!(REMOTE), "{read}");

    paired.serving.route_mut().set_online(true).await;
    let report = the_subagent_report(&steered_reports(&mut delegating.caller_provider).await);
    assert!(report.contains("Mapped while unheard."), "{report}");
    read_until(
        &paired.peer,
        delegating.caller,
        "the row settles once the Remote answers",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Completed)
        },
    )
    .await;
    assert!(
        timeout(
            std::time::Duration::from_millis(300),
            delegating.caller_provider.next_steer()
        )
        .await
        .is_err(),
        "the stretch is reported once"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_watch_left_running_on_the_remote_has_the_parent_monitoring_until_it_is_interrupted() {
    let mut paired = PairedServers::start("remote-delegation-monitoring", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    provider
        .emit_and_wait_until_observed(ProviderEvent::WatchStarted {
            watch_id: ProviderWatchId::new("logs"),
            description: "Tail the build logs".to_owned(),
        })
        .await;
    delegating
        .caller_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    complete(&provider).await;
    let woken = timeout(PROGRESS_DEADLINE, delegating.caller_provider.next_turn())
        .await
        .expect("the Report wakes the idle parent");
    woken.succeed();
    delegating
        .caller_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the parent is Monitoring the Watch its remote Subagent left running",
        |snapshot| snapshot.session.monitoring_since.is_some(),
    )
    .await;
    assert_eq!(parent.session.working_since, None);
    assert_eq!(
        parent.running_subagents, 1,
        "the Subagent Monitoring on the Remote is counted, though its Watch is not listed here"
    );
    assert!(
        parent.monitors_only_subagents(),
        "nothing of its own holds it: {:?}",
        parent.watches
    );

    // Interrupting the parent stops the Watch on the Remote, which owed it no
    // more work.
    let interrupt = format!("/v1/sessions/{}/interrupt", delegating.caller);
    let (interrupted, ()) = tokio::join!(paired.peer.ask(Method::POST, &interrupt, None), async {
        let stop = timeout(PROGRESS_DEADLINE, provider.next_watches_stop())
            .await
            .expect("the Watch stop reaches the Provider on the Remote");
        assert_eq!(stop.watches(), ["logs"]);
        stop.succeed();
    },);
    assert!(interrupted.status().is_success());
    provider
        .emit_and_wait_until_observed(ProviderEvent::WatchSettled {
            watch_id: ProviderWatchId::new("logs"),
            outcome: ProviderWatchOutcome::Stopped,
            summary: None,
            woke_agent: false,
        })
        .await;
    let idle = read_until(
        &paired.peer,
        delegating.caller,
        "the parent waits on nothing once the Watch is stopped",
        |snapshot| snapshot.session.monitoring_since.is_none(),
    )
    .await;
    assert_eq!(idle.running_subagents, 0);
    assert_eq!(
        latest_row_status(&idle, session_id).map(|(status, _)| status),
        Some(ActivityStatus::Completed),
        "only its Watch was stopped, so its row keeps its outcome"
    );
    let (tree, _updates) = open_tree(&paired.peer.descriptor(), delegating.caller).await;
    assert_eq!(
        tree.subagents
            .iter()
            .find(|entry| entry.session_id == session_id)
            .map(|entry| entry.status),
        Some(ActivityStatus::Completed),
        "and so does its entry"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn a_settled_remote_subagent_in_a_watched_tree_is_followed_and_reads_as_not_answering() {
    let mut paired = PairedServers::start("remote-delegation-watched", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;
    // Settled, with nothing more owed, it is followed only while a Client
    // watches its tree.
    until_unfollowed(&paired).await;

    let descriptor = paired.peer.descriptor();
    let (_tree, _watching) = open_tree(&descriptor, delegating.caller).await;
    paired.serving.route_mut().set_online(false).await;

    let tree = tree_until(
        &paired.peer,
        delegating.caller,
        "the watched tree reads its settled remote Subagent as not answering",
        |tree| tree.subagents.iter().any(|entry| entry.unanswered),
    )
    .await;
    assert_eq!(tree.subagents[0].session_id, session_id);
    assert_eq!(tree.subagents[0].status, ActivityStatus::Completed);
    paired.shutdown().await;
}
