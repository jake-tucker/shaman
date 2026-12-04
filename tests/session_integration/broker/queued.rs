//! Queuing Delegations behind a brokered Subagent's work: `send_to_subagent`
//! with `delivery: "queue"` (ADR 0035).
//!
//! Sent to a Subagent at work, a queued Delegation answers at once and stands
//! as no row; it waits in memory beside the Subagent, first in first out, and
//! begins a resume of its own — a fresh Turn, and a fresh row in the sending
//! Agent's Transcript — once the work ahead of it has settled. While any
//! waits, more is owed of the work it was sent for: the Report of the stretch
//! ahead says the next begins, and a wait on the Subagent waits on across it.
//! It is dropped unbegun as a stop or a failure ends the work ahead of it, and
//! with the process; who stopped it decides who is told.
//!
//! Each test acts as the MCP client the delegating Agent's harness is, and
//! reads what the Subagents' doubles were handed and what the Transcripts
//! say.

use shaman::provider::{SubagentReport, SubagentReportOutcome, SubagentStretch};

use super::stops::{acknowledge_interrupt, haiku_selection, interrupt, run_handed_child};
use super::*;

/// The first Delegation queued below.
const FIRST: &str = "Now say which of those seams the tests reach.";

/// The second Delegation queued below, behind [`FIRST`].
const SECOND: &str = "Then list the tests that reach each seam.";

/// The delegating Agent every test below sends from, as a Delegation names it
/// to the Subagent's Provider.
const CALLER: &str = "the Agent working on \"Plan the work\"";

/// `message` as the Subagent's Provider receives it from the caller.
fn delegated(message: &str) -> String {
    format!("Delegated to you through Shaman by {CALLER}.\n\n{message}")
}

/// `send_to_subagent`'s answer for `message` sent to `child` to be queued.
async fn queue(client: &mut McpClient, child: SessionId, message: &str) -> Value {
    client
        .send_to_subagent_with(json!({ "id": child, "message": message, "delivery": "queue" }))
        .await
}

/// What `send_to_subagent` answers when it queues a Delegation for `child`.
fn queued(child: SessionId) -> Value {
    json!({ "session_id": child, "delivered": "queued" })
}

/// The Subagent Reports the next steer of the caller's working Turn
/// delivers, taken up as its Provider would.
async fn reports_steered(
    caller: &mut ControlledProviderSession,
    what: &str,
) -> Vec<SubagentReport> {
    let steer = timeout(PROGRESS_DEADLINE, caller.next_steer())
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    let reports = steer
        .reports()
        .iter()
        .map(|report| as_subagent(report).clone())
        .collect();
    steer.succeed();
    reports
}

/// Subagent Reports the caller's working Turn is steered with, taken up
/// steer by steer until `count` have come.
async fn reports_until(
    caller: &mut ControlledProviderSession,
    count: usize,
    what: &str,
) -> Vec<SubagentReport> {
    let mut reports = Vec::new();
    while reports.len() < count {
        reports.extend(reports_steered(caller, what).await);
    }
    reports
}

/// The one Subagent Report the next steer of the caller's working Turn
/// delivers.
async fn report_steered(caller: &mut ControlledProviderSession, what: &str) -> SubagentReport {
    let mut reports = reports_steered(caller, what).await;
    assert_eq!(reports.len(), 1, "one Report: {reports:?}");
    reports.remove(0)
}

/// The Turn `provider` is next asked to begin, as `what` it is.
async fn next_turn(
    provider: &mut ControlledProviderSession,
    what: &str,
) -> crate::support::provider::TurnStart {
    timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .unwrap_or_else(|_| panic!("{what}"))
}

/// Every Subagent row `snapshot` holds for `child`, in the order added.
fn rows_for(snapshot: &SessionSnapshot, child: SessionId) -> Vec<&Activity> {
    snapshot
        .activities
        .iter()
        .filter(|activity| {
            matches!(activity, Activity::Subagent { session_id, .. } if *session_id == child)
        })
        .collect()
}

/// What each row `snapshot` holds for `child` describes, in order.
fn described(snapshot: &SessionSnapshot, child: SessionId) -> Vec<String> {
    rows_for(snapshot, child)
        .into_iter()
        .map(|row| match row {
            Activity::Subagent { description, .. } => description.clone(),
            _ => unreachable!(),
        })
        .collect()
}

/// How many Delegations wait queued behind `child`'s work, as its own
/// Session says.
async fn queued_behind(descriptor: &RuntimeDescriptor, child: SessionId) -> usize {
    read_session(descriptor, child).await.queued_delegations
}

/// Reads `child` until its Session says `count` Delegations wait queued.
async fn until_queued(descriptor: &RuntimeDescriptor, child: SessionId, count: usize) {
    read_until(
        descriptor,
        child,
        "the Subagent's Session says how many wait queued",
        |snapshot| snapshot.queued_delegations == count,
    )
    .await;
}

/// The Subagent's working Turn completes at its Provider's boundary.
async fn complete(provider: &ControlledProviderSession) {
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
}

async fn shut_down(delegating: Delegating) {
    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_queued_delegation_answers_at_once_and_begins_a_resume_of_its_own_once_the_work_settles()
{
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-resume", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    let (tree, mut updates) = open_tree(&descriptor, delegating.caller).await;
    let mut revision = tree.revision;

    assert_eq!(
        queue(&mut delegating.client, child_id, FIRST).await,
        queued(child_id),
        "a Subagent at work queues the Delegation, answering at once"
    );
    assert!(
        child_provider.try_next_steer().is_none(),
        "a queued delegation never steers"
    );
    assert_eq!(queued_behind(&descriptor, child_id).await, 1);
    let caller = read_session(&descriptor, delegating.caller).await;
    assert_eq!(
        rows_for(&caller, child_id).len(),
        1,
        "nothing stands for the queued delegation until it begins"
    );
    let changes = changes_until(&mut updates, &mut revision, |change| {
        matches!(
            change,
            SubagentTreeChange::SubagentQueuedDelegationsChanged { .. }
        )
    })
    .await;
    assert_eq!(
        changes.last(),
        Some(&SubagentTreeChange::SubagentQueuedDelegationsChanged {
            session_id: child_id,
            queued_delegations: 1,
        }),
        "the tree says how many wait queued behind the Subagent"
    );
    let reading = delegating.client.read_subagent(child_id).await;
    assert_eq!(reading["status"], json!("working"));
    assert_eq!(reading["still_running"]["queued_delegations"], json!(1));

    complete(&child_provider).await;
    let report = report_steered(
        &mut delegating.caller_provider,
        "the stretch ahead of the queued delegation is reported",
    )
    .await;
    assert_eq!(report.outcome, SubagentReportOutcome::Completed);
    assert_eq!(report.left_running.queued_delegations, 1);
    assert!(
        report.promises_another(),
        "the Report says the queued delegation begins next, and another follows"
    );
    let resumed = next_turn(
        &mut child_provider,
        "the queued delegation begins a resume of its own",
    )
    .await;
    assert_eq!(resumed.prompt(), delegated(FIRST));
    resumed.succeed();

    let child = read_until(
        &descriptor,
        child_id,
        "the resume works in the Subagent's own Session",
        |snapshot| snapshot.turns.len() == 2 && snapshot.queued_delegations == 0,
    )
    .await;
    assert_eq!(child.turns[1].status, TurnStatus::Active);
    let caller = read_until(
        &descriptor,
        delegating.caller,
        "the resume stands as a row of its own once it begins",
        |snapshot| rows_for(snapshot, child_id).len() == 2,
    )
    .await;
    assert_eq!(described(&caller, child_id)[1], FIRST);
    let changes = changes_until(&mut updates, &mut revision, |change| {
        matches!(
            change,
            SubagentTreeChange::SubagentQueuedDelegationsChanged {
                queued_delegations: 0,
                ..
            }
        )
    })
    .await;
    assert!(!changes.is_empty());

    complete(&child_provider).await;
    let last = report_steered(&mut delegating.caller_provider, "the resume is reported").await;
    assert_eq!(last.left_running.queued_delegations, 0);
    assert!(!last.promises_another());

    shut_down(delegating).await;
}

#[tokio::test]
async fn queued_delegations_begin_one_resume_each_in_the_order_they_were_sent() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-fifo", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;

    assert_eq!(
        queue(&mut delegating.client, child_id, FIRST).await,
        queued(child_id)
    );
    assert_eq!(
        queue(&mut delegating.client, child_id, SECOND).await,
        queued(child_id)
    );
    assert_eq!(queued_behind(&descriptor, child_id).await, 2);

    complete(&child_provider).await;
    let report = report_steered(&mut delegating.caller_provider, "the spawn's stretch").await;
    assert_eq!(report.left_running.queued_delegations, 2);
    let first = next_turn(&mut child_provider, "the first queued begins first").await;
    assert_eq!(first.prompt(), delegated(FIRST));
    first.succeed();
    until_queued(&descriptor, child_id, 1).await;

    complete(&child_provider).await;
    let report = report_steered(&mut delegating.caller_provider, "the first resume").await;
    assert_eq!(
        report.left_running.queued_delegations, 1,
        "the Report of each stretch counts what still waits behind it"
    );
    let second = next_turn(&mut child_provider, "the second begins next").await;
    assert_eq!(second.prompt(), delegated(SECOND));
    second.succeed();
    until_queued(&descriptor, child_id, 0).await;

    complete(&child_provider).await;
    let report = report_steered(&mut delegating.caller_provider, "the second resume").await;
    assert!(!report.promises_another());
    let caller = read_until(
        &descriptor,
        delegating.caller,
        "a row for each stretch",
        |snapshot| rows_for(snapshot, child_id).len() == 3,
    )
    .await;
    assert_eq!(
        described(&caller, child_id),
        ["Survey the Provider seams", FIRST, SECOND],
        "each queued delegation stands as a row of its own, in the order sent"
    );
    let child = read_session(&descriptor, child_id).await;
    assert_eq!(child.turns.len(), 3);

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_settled_subagent_is_resumed_whichever_delivery_is_asked() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-idle", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the spawn's stretch").await;
    read_until(
        &descriptor,
        child_id,
        "the Subagent has settled",
        |snapshot| snapshot.turns[0].status == TurnStatus::Completed,
    )
    .await;

    let (answer, ()) = tokio::join!(queue(&mut delegating.client, child_id, FIRST), async {
        next_turn(
            &mut child_provider,
            "the message resumes the Subagent at once",
        )
        .await
        .succeed();
    });
    assert_eq!(
        answer,
        json!({ "session_id": child_id, "delivered": "resumed" }),
        "nothing is at work to queue behind"
    );
    assert_eq!(queued_behind(&descriptor, child_id).await, 0);

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_steer_to_a_subagent_whose_provider_takes_none_is_refused_pointing_at_the_queue() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-no-steer", None).await;
    let descriptor = delegating.descriptor.clone();
    delegating.hosted.runtimes[1].withdraw_steer();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;

    let refusal = delegating
        .client
        .refusal(
            "send_to_subagent",
            json!({ "id": child_id, "message": FIRST }),
        )
        .await;
    assert!(
        refusal.contains("cannot take a message into a turn under way")
            && refusal.contains("\"delivery\": \"queue\""),
        "the Agent is told to queue the Delegation instead: {refusal}"
    );
    assert!(
        refusal.contains("wait_subagents"),
        "or to wait for the Subagent's Report: {refusal}"
    );
    assert_eq!(queued_behind(&descriptor, child_id).await, 0);

    assert_eq!(
        queue(&mut delegating.client, child_id, FIRST).await,
        queued(child_id),
        "a Provider that takes no steer still takes a queued delegation"
    );
    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the spawn's stretch").await;
    let resumed = next_turn(&mut child_provider, "the queued delegation begins").await;
    assert_eq!(resumed.prompt(), delegated(FIRST));
    resumed.succeed();

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_failing_stretch_drops_what_was_queued_behind_it_and_its_report_says_so() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-failed", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;
    queue(&mut delegating.client, child_id, SECOND).await;

    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnFailed {
            message: "the sandbox refused the command".to_owned(),
        })
        .await;
    let report = report_steered(&mut delegating.caller_provider, "the failure is reported").await;
    assert_eq!(report.outcome, SubagentReportOutcome::Failed);
    assert_eq!(
        report.dropped_queued_delegations, 2,
        "the failed stretch's Report folds in what it dropped"
    );
    assert_eq!(report.left_running.queued_delegations, 0);
    assert!(!report.promises_another());
    until_queued(&descriptor, child_id, 0).await;
    assert!(
        child_provider.try_next_turn().is_none(),
        "nothing queued begins behind a failure"
    );
    assert_eq!(read_session(&descriptor, child_id).await.turns.len(), 1);
    let reading = delegating.client.read_subagent(child_id).await;
    assert_eq!(reading["status"], json!("failed"));
    assert_eq!(reading["still_running"]["queued_delegations"], json!(0));

    shut_down(delegating).await;
}

#[tokio::test]
async fn the_users_stop_drops_what_was_queued_and_the_stopped_report_says_so() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-user-stop", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;

    let (response, ()) = tokio::join!(
        interrupt(&descriptor, child_id),
        acknowledge_interrupt(&mut child_provider, "the Subagent's own"),
    );
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    until_queued(&descriptor, child_id, 0).await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let report = report_steered(&mut delegating.caller_provider, "the stop is reported").await;
    assert_eq!(report.outcome, SubagentReportOutcome::Stopped);
    assert_eq!(
        report.dropped_queued_delegations, 1,
        "the Agent that queued it is told it was dropped"
    );
    assert!(child_provider.try_next_turn().is_none());

    shut_down(delegating).await;
}

#[tokio::test]
async fn the_delegating_agents_own_stop_drops_what_it_queued_without_telling_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-own-stop", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;

    let (answer, ()) = tokio::join!(
        delegating.client.stop_subagent(child_id),
        acknowledge_interrupt(&mut child_provider, "the Subagent's own"),
    );
    assert_eq!(answer, json!({ "session_id": child_id, "stopped": true }));
    until_queued(&descriptor, child_id, 0).await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    let report = report_steered(&mut delegating.caller_provider, "the stop is reported").await;
    assert_eq!(report.outcome, SubagentReportOutcome::Stopped);
    assert_eq!(
        report.dropped_queued_delegations, 0,
        "the Agent that stopped it is not told what its own stop dropped"
    );
    assert!(child_provider.try_next_turn().is_none());

    shut_down(delegating).await;
}

#[tokio::test]
async fn interrupting_the_parent_drops_what_was_queued_and_tells_no_one() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-parent-stop", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;

    let (response, (), ()) = tokio::join!(
        interrupt(&descriptor, delegating.caller),
        acknowledge_interrupt(&mut delegating.caller_provider, "the parent's own"),
        acknowledge_interrupt(&mut child_provider, "the brokered Subagent's own"),
    );
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    until_queued(&descriptor, child_id, 0).await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    delegating
        .caller_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    read_until(
        &descriptor,
        delegating.caller,
        "nothing beneath the parent works on",
        |snapshot| snapshot.working_since().is_none(),
    )
    .await;
    assert!(child_provider.try_next_turn().is_none());
    assert!(
        delegating.caller_provider.try_next_steer().is_none()
            && delegating.caller_provider.try_next_turn().is_none(),
        "the interrupted parent is told nothing of what it stopped"
    );

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_queued_delegation_that_cannot_begin_is_reported_failed_on_its_own() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-unbegun", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;
    queue(&mut delegating.client, child_id, SECOND).await;

    // The user turns the Subagent's Provider off while it works: its Turn
    // runs on, but no queued delegation may begin a Turn on it after.
    mutate_setting(
        &descriptor,
        SettingMutation::ProviderCodexEnabled { value: Some(false) },
    )
    .await;
    complete(&child_provider).await;
    let reports = reports_until(
        &mut delegating.caller_provider,
        2,
        "the completed stretch and the queued delegations' drop are reported",
    )
    .await;
    let [completed, dropped] = reports.as_slice() else {
        panic!("two Reports: {reports:?}")
    };
    assert_eq!(completed.outcome, SubagentReportOutcome::Completed);
    assert_eq!(completed.left_running.queued_delegations, 2);
    assert_eq!(dropped.outcome, SubagentReportOutcome::Failed);
    assert_eq!(dropped.stretch, SubagentStretch::Unbegun);
    assert_eq!(dropped.dropped_queued_delegations, 2);
    assert!(
        dropped
            .error
            .as_deref()
            .is_some_and(|error| error.contains("turned off")),
        "the Report says why they could not begin: {dropped:?}"
    );
    until_queued(&descriptor, child_id, 0).await;
    let caller = read_session(&descriptor, delegating.caller).await;
    assert_eq!(
        rows_for(&caller, child_id).len(),
        1,
        "nothing that never began stands as a row"
    );
    assert_eq!(
        delegating
            .client
            .wait_subagents(json!({ "ids": [child_id], "timeout_seconds": 10 }))
            .await["settled"][0]["session_id"],
        json!(child_id),
        "and a wait on the Subagent answers, nothing more being owed"
    );

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_wait_on_the_subagent_waits_across_the_stretches_queued_behind_its_work() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-wait", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;
    let mut waiting = McpClient::handed(&delegating.handoff);
    waiting.initialize().await;

    let wait = tokio::spawn(async move {
        waiting
            .wait_subagents(json!({ "ids": [child_id], "timeout_seconds": 600 }))
            .await
    });
    // Waiting before any stretch settles.
    read_until(
        &descriptor,
        delegating.caller,
        "the caller reads as waiting on its Subagents",
        |snapshot| snapshot.waiting_on_subagents.is_some(),
    )
    .await;
    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the spawn's stretch").await;
    let resumed = next_turn(&mut child_provider, "the queued delegation begins").await;
    resumed.succeed();
    read_until(
        &descriptor,
        child_id,
        "the queued stretch works",
        |snapshot| snapshot.turns.len() == 2 && snapshot.turns[1].agent.is_some(),
    )
    .await;
    assert!(
        !wait.is_finished(),
        "a stretch settling with another queued behind it settles no wait"
    );

    say(
        &descriptor,
        child_id,
        &child_provider,
        "Two tests reach it.",
    )
    .await;
    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the queued stretch").await;
    let answer = timeout(PROGRESS_DEADLINE, wait)
        .await
        .expect("the wait answers once the queued stretch settles")
        .expect("the wait runs to its answer");
    assert_eq!(answer["timed_out"], json!(false));
    assert_eq!(answer["settled"][0]["session_id"], json!(child_id));
    assert_eq!(answer["settled"][0]["status"], json!("completed"));
    assert_eq!(
        answer["settled"][0]["message"],
        json!("Two tests reach it."),
        "the wait answers with the queued stretch, the last of the work"
    );

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_restart_drops_what_was_queued() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let channel = "broker-queue-restart";
    let mut delegating = delegating(state_dir.path(), channel, None).await;
    let (child_id, child_provider) = spawn_working_child(&mut delegating).await;
    queue(&mut delegating.client, child_id, FIRST).await;
    shut_down(delegating).await;
    drop(child_provider);

    let mut restarted = host_providers(state_dir.path(), channel, None).await;
    let descriptor = restarted.server.descriptor().clone();
    let child = read_session(&descriptor, child_id).await;
    assert_eq!(child.turns.len(), 1, "nothing queued began");
    assert_eq!(child.turns[0].status, TurnStatus::Failed);
    assert_eq!(child.queued_delegations, 0, "nothing waits queued");
    assert!(
        restarted.codex.try_next_start().is_none(),
        "no Provider is started to begin it"
    );

    restarted.server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_queued_delegation_a_lowered_concurrency_cap_refuses_is_reported_failed_on_its_own() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-capped", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, child_provider) = spawn_working_child(&mut delegating).await;
    let (_sibling_id, _sibling_provider) = spawn_working_child(&mut delegating).await;
    assert_eq!(
        queue(&mut delegating.client, child_id, FIRST).await,
        queued(child_id),
        "room under the cap is asked once its turn comes, not as it is queued"
    );

    // The user lowers the cap while both work: when the first settles, the
    // other alone fills it.
    mutate_setting(
        &descriptor,
        SettingMutation::BrokerMaxConcurrentSubagents { value: Some(1) },
    )
    .await;
    complete(&child_provider).await;
    let reports = reports_until(
        &mut delegating.caller_provider,
        2,
        "the completed stretch and the queued delegation's drop are reported",
    )
    .await;
    let [completed, dropped] = reports.as_slice() else {
        panic!("two Reports: {reports:?}")
    };
    assert_eq!(completed.left_running.queued_delegations, 1);
    assert_eq!(dropped.outcome, SubagentReportOutcome::Failed);
    assert_eq!(dropped.stretch, SubagentStretch::Unbegun);
    assert_eq!(dropped.dropped_queued_delegations, 1);
    assert!(
        dropped
            .error
            .as_deref()
            .is_some_and(|error| error.contains("`broker.maxConcurrentSubagents`")),
        "the Report names the cap that refused it: {dropped:?}"
    );
    until_queued(&descriptor, child_id, 0).await;
    assert_eq!(read_session(&descriptor, child_id).await.turns.len(), 1);

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_queued_delegation_waits_behind_a_continuation_without_stopping_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-continuation", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the spawn's stretch").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::ContinuationStarted {
            selection: codex_selection("high"),
        })
        .await;
    read_until(
        &descriptor,
        child_id,
        "the Subagent works on in a Continuation",
        |snapshot| snapshot.turns.len() == 2,
    )
    .await;

    assert_eq!(
        queue(&mut delegating.client, child_id, FIRST).await,
        queued(child_id),
        "a Continuation is work the Delegation queues behind"
    );
    assert!(
        child_provider.try_next_interrupt().is_none(),
        "and queuing stops nothing, where a steer would stop the Continuation"
    );
    until_queued(&descriptor, child_id, 1).await;

    complete(&child_provider).await;
    let resumed = next_turn(
        &mut child_provider,
        "the queued delegation begins once the Continuation settles",
    )
    .await;
    assert_eq!(resumed.prompt(), delegated(FIRST));
    resumed.succeed();
    let child = read_until(
        &descriptor,
        child_id,
        "the resume follows the Continuation",
        |snapshot| snapshot.turns.len() == 3,
    )
    .await;
    assert_eq!(child.turns[1].status, TurnStatus::Completed);
    assert_eq!(
        rows_for(
            &read_session(&descriptor, delegating.caller).await,
            child_id
        )
        .len(),
        2,
        "the resume stands as a row of its own; the Continuation as none"
    );

    shut_down(delegating).await;
}

#[tokio::test]
async fn a_steer_held_as_the_turn_ends_begins_ahead_of_a_delegation_queued_after_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-queue-order", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = spawn_working_child(&mut delegating).await;
    let mut steering = McpClient::handed(&delegating.handoff);
    steering.initialize().await;

    // A steer reaches the Turn as it ends, and is held; a Delegation queued
    // after it waits behind whatever the steer begins.
    let steer = tokio::spawn(async move { steering.send_to_subagent(child_id, SECOND).await });
    timeout(PROGRESS_DEADLINE, child_provider.next_steer())
        .await
        .expect("the steer is offered to the working Turn")
        .fail("no turn is running");
    assert_eq!(
        queue(&mut delegating.client, child_id, FIRST).await,
        queued(child_id)
    );
    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the spawn's stretch").await;
    let resumed = next_turn(
        &mut child_provider,
        "the steer, sent first, begins the next Turn",
    )
    .await;
    assert_eq!(resumed.prompt(), delegated(SECOND));
    resumed.succeed();
    assert_eq!(
        timeout(PROGRESS_DEADLINE, steer)
            .await
            .expect("the held steer's call answers once it begins a Turn")
            .expect("the call runs to its answer"),
        json!({ "session_id": child_id, "delivered": "resumed" })
    );
    until_queued(&descriptor, child_id, 1).await;
    assert!(
        child_provider.try_next_steer().is_none(),
        "the queued delegation waits behind that Turn rather than steering it"
    );

    complete(&child_provider).await;
    report_steered(&mut delegating.caller_provider, "the steer's resume").await;
    let queued_turn = next_turn(&mut child_provider, "the queued delegation begins next").await;
    assert_eq!(queued_turn.prompt(), delegated(FIRST));
    queued_turn.succeed();

    shut_down(delegating).await;
}

/// A Session at work whose Agent spawned a Subagent that spawned one in
/// turn, each working: the delegating fixture, the Subagent, its Provider and
/// its Agent's Broker client, and the Subagent it spawned with its Provider.
async fn three_deep(
    channel: &str,
    state_dir: &std::path::Path,
) -> (
    Delegating,
    (SessionId, ControlledProviderSession, McpClient),
    (SessionId, ControlledProviderSession),
) {
    let mut delegating = delegating(state_dir, channel, None).await;
    let child_id = delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (child_provider, child_handoff) =
        run_handed_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    let grandchild_id = child_client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (grandchild_provider, _) =
        run_child(&mut delegating.hosted.claude, haiku_selection()).await;
    (
        delegating,
        (child_id, child_provider, child_client),
        (grandchild_id, grandchild_provider),
    )
}

#[tokio::test]
async fn each_agent_that_queued_behind_a_failing_stretch_is_told_of_its_own_drop() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let (
        mut delegating,
        (_child_id, mut child_provider, mut child_client),
        (grandchild_id, grandchild_provider),
    ) = three_deep("broker-queue-callers-failed", state_dir.path()).await;
    let descriptor = delegating.descriptor.clone();
    assert_eq!(
        queue(&mut child_client, grandchild_id, FIRST).await,
        queued(grandchild_id)
    );
    assert_eq!(
        queue(&mut delegating.client, grandchild_id, SECOND).await,
        queued(grandchild_id),
        "an Agent above may queue for a Subagent beneath its own"
    );
    until_queued(&descriptor, grandchild_id, 2).await;

    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnFailed {
            message: "the sandbox refused the command".to_owned(),
        })
        .await;
    let folded = report_steered(&mut child_provider, "its delegating Agent is told").await;
    assert_eq!(folded.outcome, SubagentReportOutcome::Failed);
    assert_eq!(folded.stretch, SubagentStretch::Delegated);
    assert_eq!(
        folded.dropped_queued_delegations, 1,
        "the failed stretch's own Report tells its Agent of its own queued delegation alone"
    );
    let alone = report_steered(
        &mut delegating.caller_provider,
        "the Agent above is told in a Report of its own",
    )
    .await;
    assert_eq!(alone.subagent, grandchild_id);
    assert_eq!(alone.stretch, SubagentStretch::Unbegun);
    assert_eq!(alone.dropped_queued_delegations, 1);
    assert!(
        alone
            .error
            .as_deref()
            .is_some_and(|error| error.contains("failed before they could begin")),
        "{alone:?}"
    );

    shut_down(delegating).await;
}

#[tokio::test]
async fn stopping_the_subagent_between_tells_only_the_agent_above_it_of_what_it_queued_beneath() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let (
        mut delegating,
        (child_id, mut child_provider, mut child_client),
        (grandchild_id, mut grandchild_provider),
    ) = three_deep("broker-queue-callers-stopped", state_dir.path()).await;
    let descriptor = delegating.descriptor.clone();
    queue(&mut child_client, grandchild_id, FIRST).await;
    queue(&mut delegating.client, grandchild_id, SECOND).await;
    until_queued(&descriptor, grandchild_id, 2).await;

    // The user stops the Subagent in the middle, which carries down to the
    // one beneath it.
    let (response, (), ()) = tokio::join!(
        interrupt(&descriptor, child_id),
        acknowledge_interrupt(&mut child_provider, "the stopped Subagent's own"),
        acknowledge_interrupt(&mut grandchild_provider, "the Subagent beneath's own"),
    );
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    until_queued(&descriptor, grandchild_id, 0).await;
    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
        .await;

    let mut reports = reports_until(
        &mut delegating.caller_provider,
        2,
        "the Agent above hears of the stop and of what it queued beneath",
    )
    .await;
    reports.sort_by_key(|report| report.subagent == grandchild_id);
    let [stopped, dropped] = reports.as_slice() else {
        panic!("two Reports: {reports:?}")
    };
    assert_eq!(stopped.subagent, child_id);
    assert_eq!(stopped.outcome, SubagentReportOutcome::Stopped);
    assert_eq!(
        (
            dropped.subagent,
            dropped.stretch,
            dropped.dropped_queued_delegations
        ),
        (grandchild_id, SubagentStretch::Unbegun, 1),
        "the grandparent stopped nothing, so is told what it queued was dropped"
    );
    assert!(
        child_provider.try_next_steer().is_none() && child_provider.try_next_turn().is_none(),
        "the stopped Subagent is told nothing of what it queued beneath itself"
    );
    assert!(grandchild_provider.try_next_turn().is_none());

    shut_down(delegating).await;
}
