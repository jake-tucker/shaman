//! A Delegation queued behind a remote brokered Subagent's work, as the
//! Server of the Session that queued it holds it: owed until its Remote
//! begins it or drops it — a stop, or the stretch ahead failing — and, once
//! dropped there, owed no longer here, so a wait on its delegating Agent's
//! Subagents answers and its parent settles.

use super::*;

/// Queues `message` behind the work of the remote Subagent `session_id`
/// for the Agent of `delegating`.
async fn queue(delegating: &mut Delegating, session_id: SessionId, message: &str) {
    let sent = delegating
        .client
        .call_tool(
            "send_to_subagent",
            json!({
                "id": session_id,
                "message": message,
                "summary": "Map the tests next",
                "delivery": "queue",
            }),
        )
        .await;
    assert_ne!(sent["isError"], json!(true), "{sent}");
    assert_eq!(
        sent["structuredContent"]["delivered"],
        json!("queued"),
        "{sent}"
    );
}

/// An id-less `wait_subagents` from the Agent of `delegating` answers at
/// once that nothing it spawned is owed more, rather than running out.
async fn nothing_left_to_wait_on(delegating: &mut Delegating) {
    let waited = delegating
        .client
        .wait_subagents(json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(waited["timed_out"], json!(false), "{waited}");
    assert_eq!(waited["settled"], json!([]), "{waited}");
    assert!(
        waited["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("nothing to wait on")),
        "{waited}"
    );
}

/// Every Report the caller's working Turn is steered with until `count`
/// Subagent Reports have come, rendered.
async fn subagent_reports(caller: &mut ControlledProviderSession, count: usize) -> Vec<String> {
    let mut told = Vec::new();
    while told.len() < count {
        told.extend(
            steered_reports(caller)
                .await
                .iter()
                .map(|report| as_subagent(report).to_string()),
        );
    }
    told
}

/// The caller's Turn completes, and the parent settles: nothing beneath it
/// keeps it Working.
async fn parent_settles(paired: &PairedServers, delegating: &Delegating) {
    complete(&delegating.caller_provider).await;
    read_until(
        &paired.peer,
        delegating.caller,
        "the parent settles once nothing beneath it is owed",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
}

#[tokio::test]
async fn stopping_a_remote_subagent_with_a_delegation_queued_owes_nothing_more_of_it() {
    let mut paired = PairedServers::start("remote-delegation-queued-stop", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    queue(&mut delegating, session_id, "Then map the tests.").await;

    let (stopped, ()) = tokio::join!(
        delegating
            .client
            .call_tool("stop_subagent", json!({ "id": session_id })),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_interrupt())
                .await
                .expect("the stop reaches the Subagent's Provider on the Remote")
                .succeed();
        },
    );
    assert_eq!(
        stopped["structuredContent"]["stopped"],
        json!(true),
        "{stopped}"
    );
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    subagent_reports(&mut delegating.caller_provider, 1).await;

    nothing_left_to_wait_on(&mut delegating).await;
    assert!(
        timeout(std::time::Duration::from_millis(300), provider.next_turn())
            .await
            .is_err(),
        "what was queued never begins on the Remote"
    );
    parent_settles(&paired, &delegating).await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_remote_stretch_failing_with_a_delegation_queued_owes_nothing_more_of_it() {
    let mut paired = PairedServers::start("remote-delegation-queued-failed", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    queue(&mut delegating, session_id, "Then map the tests.").await;

    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnFailed {
            message: "the model went away".to_owned(),
        })
        .await;
    let reports = subagent_reports(&mut delegating.caller_provider, 1).await;
    assert!(reports[0].contains("failed"), "{reports:?}");
    assert!(reports[0].contains("queued"), "{reports:?}");

    nothing_left_to_wait_on(&mut delegating).await;
    parent_settles(&paired, &delegating).await;
    paired.shutdown().await;
}

#[tokio::test]
async fn a_queued_stretch_beginning_and_settling_while_the_remote_is_unheard_leaves_the_parent_settled()
 {
    let mut paired = PairedServers::start("remote-delegation-queued-unheard", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, mut provider) = working_remote(&mut paired, &mut delegating).await;
    queue(&mut delegating, session_id, "Then map the tests.").await;

    paired.serving.route_mut().set_online(false).await;
    write_agent_message(&provider, "Mapped the seams.").await;
    complete(&provider).await;
    let turn = timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .expect("the queued message begins a stretch on the Remote");
    turn.succeed();
    write_agent_message(&provider, "Mapped the tests.").await;
    complete(&provider).await;

    paired.serving.route_mut().set_online(true).await;
    let reports = subagent_reports(&mut delegating.caller_provider, 2).await;
    assert!(reports[0].contains("Mapped the seams."), "{reports:?}");
    assert!(reports[1].contains("Mapped the tests."), "{reports:?}");
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "both stretches stand settled rows",
        |snapshot| {
            let rows = rows_for(snapshot, session_id);
            rows.len() == 2
                && rows.iter().all(|row| {
                    matches!(
                        row,
                        Activity::Subagent {
                            status: ActivityStatus::Completed,
                            ..
                        }
                    )
                })
        },
    )
    .await;
    let Activity::Subagent { description, .. } = rows_for(&parent, session_id)[1] else {
        unreachable!()
    };
    assert_eq!(description, "Map the tests next");
    nothing_left_to_wait_on(&mut delegating).await;
    parent_settles(&paired, &delegating).await;
    paired.shutdown().await;
}
