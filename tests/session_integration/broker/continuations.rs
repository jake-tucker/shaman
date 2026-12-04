//! The work a Delegation sets going, followed past its Turn (CONTEXT.md:
//! Subagent Report). A delegating Agent is owed Reports of what its
//! Delegation set going until all of it has settled: the Turn itself, the
//! Watches it left running, the Subagents it set working, and every
//! Continuation those wake, each reported once as it settles. A Report of a
//! stretch that leaves any of it live says so and that another follows; a
//! Continuation's says it is one; and where the last Watch ends with no
//! Continuation to come, the delegating Agent is told once that nothing more
//! is owed — unless its own stop ended them. None of it adds a row to the
//! delegating Agent's Transcript.
//!
//! Each test reads what the parent's double was handed, which is what its
//! Agent would read.

use shaman::provider::{
    LeftRunning, ProviderWatchId, ProviderWatchOutcome, Report, SubagentReport,
    SubagentReportOutcome, SubagentStretch, SubagentWorkEnded, WorkEnding,
};

use super::reports::{ANSWER, report_of};
use super::stops::{haiku_selection, run_handed_child};
use super::*;

fn watch_started(watch: &str, description: &str) -> ProviderEvent {
    ProviderEvent::WatchStarted {
        watch_id: ProviderWatchId::new(watch),
        description: description.to_owned(),
    }
}

/// A Watch settling of itself, waking its Agent where `woke_agent`.
fn watch_settled(watch: &str, woke_agent: bool) -> ProviderEvent {
    ProviderEvent::WatchSettled {
        watch_id: ProviderWatchId::new(watch),
        outcome: if woke_agent {
            ProviderWatchOutcome::Completed
        } else {
            ProviderWatchOutcome::Stopped
        },
        summary: None,
        woke_agent,
    }
}

/// The Turn `provider` is next asked to begin, as `what`.
async fn next_turn(
    provider: &mut ControlledProviderSession,
    what: &str,
) -> crate::support::provider::TurnStart {
    timeout(PROGRESS_DEADLINE, provider.next_turn())
        .await
        .unwrap_or_else(|_| panic!("{what}"))
}

/// Takes up the Continuation a Report wakes the idle parent's Provider into,
/// answering the Reports it carried, and settles it at that Provider's own
/// boundary, as its Agent answering them would.
async fn woken_with(delegating: &mut Delegating, what: &str) -> Vec<Report> {
    let woken = next_turn(&mut delegating.caller_provider, what).await;
    let reports = woken.reports().to_vec();
    woken.succeed();
    delegating
        .caller_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    reports
}

/// The Report of the Continuation of `child`'s Session, the Turn at
/// `index`, as `caller` is owed it: told as one, with its final Message
/// `final_message`, and `watches` live still.
fn continuation_report(
    child: &SessionSnapshot,
    index: usize,
    final_message: Option<&str>,
    watches: &[&str],
) -> Report {
    SubagentReport::new(
        child.session.id,
        "Researcher",
        SubagentReportOutcome::Completed,
        child.turns[index].worked_ms(),
        final_message,
        None,
    )
    .left_working(
        SubagentStretch::Continuation,
        LeftRunning {
            watches: watches.iter().map(|watch| (*watch).to_owned()).collect(),
            ..LeftRunning::default()
        },
    )
    .into()
}

/// Reads `child_id` until its Turn at `index` has settled.
async fn settled_turn(
    descriptor: &RuntimeDescriptor,
    child_id: SessionId,
    index: usize,
) -> SessionSnapshot {
    read_until(
        descriptor,
        child_id,
        "the Subagent's Turn settles",
        |snapshot| {
            snapshot
                .turns
                .get(index)
                .is_some_and(|turn| turn.status != TurnStatus::Active)
        },
    )
    .await
}

/// A brokered Subagent spawned by the Session `delegating` holds, whose
/// first Turn left the Watch "cargo test" running as it settled, and whose
/// parent — its own Turn settled first — has taken the Report of that Turn,
/// which says so.
async fn settled_watching(delegating: &mut Delegating) -> (SessionId, ControlledProviderSession) {
    let (child_id, child_provider) = spawn_working_child(delegating).await;
    settle_callers_turn(delegating, "the parent settles while its Subagent works").await;
    child_provider
        .emit_and_wait_until_observed(watch_started("watch-tests", "cargo test"))
        .await;
    say(&delegating.descriptor, child_id, &child_provider, ANSWER).await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let reports = woken_with(delegating, "the Turn's Report wakes the parent").await;
    let caller = read_session(&delegating.descriptor, delegating.caller).await;
    let Report::Subagent(expected) = report_of(
        &caller,
        child_id,
        SubagentReportOutcome::Completed,
        Some(ANSWER),
    ) else {
        unreachable!()
    };
    assert_eq!(
        reports,
        [Report::from(expected.left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                watches: vec!["cargo test".to_owned()],
                ..LeftRunning::default()
            }
        ))],
        "the Report of a Turn that left a Watch running names it and says another follows"
    );
    assert!(as_subagent(&reports[0]).promises_another());
    (child_id, child_provider)
}

#[tokio::test]
async fn a_continuation_a_watch_wakes_is_reported_and_adds_no_row() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-watch", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, child_provider) = settled_watching(&mut delegating).await;

    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", true))
        .await;
    say(&descriptor, child_id, &child_provider, "The tests pass.").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let child = settled_turn(&descriptor, child_id, 1).await;
    assert!(child.turns[1].is_continuation());

    let reports = woken_with(
        &mut delegating,
        "the Continuation's Report wakes the parent",
    )
    .await;
    assert_eq!(
        reports,
        [continuation_report(&child, 1, Some("The tests pass."), &[])],
        "the Continuation is told as one, with nothing of the work left running"
    );
    let caller = read_session(&descriptor, delegating.caller).await;
    assert_eq!(
        caller
            .activities
            .iter()
            .filter(|activity| matches!(activity, Activity::Subagent { .. }))
            .count(),
        1,
        "the Continuation adds no row"
    );
    assert_eq!(row_status(&caller, child_id).0, ActivityStatus::Completed);
    assert!(
        delegating.caller_provider.try_next_turn().is_none(),
        "and nothing more is owed"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

/// The Report that nothing more is owed of `child_id`'s delegated work, its
/// last ending as `ending` says.
fn work_ended(child_id: SessionId, ending: WorkEnding) -> Report {
    SubagentWorkEnded {
        subagent: child_id,
        name: "Researcher".to_owned(),
        ending,
        origin: None,
    }
    .into()
}

/// Spawns another Subagent and has it settle at once, answering the Report
/// of it the idle parent is woken with: the first the parent hears since
/// whatever came before, so any Report owed it before would come first.
async fn next_report_is_a_later_subagents(delegating: &mut Delegating) {
    let after = delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (after_provider, _) =
        run_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    after_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let reports = woken_with(delegating, "the later Subagent's Report wakes the parent").await;
    assert_eq!(
        reports
            .iter()
            .map(|report| as_subagent(report).subagent)
            .collect::<Vec<_>>(),
        [after],
        "nothing was told before the later Subagent's Report: {reports:?}"
    );
}

#[tokio::test]
async fn watches_ending_waking_no_one_are_told_once_as_nothing_more_owed() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-ended", None).await;
    let (child_id, child_provider) = settled_watching(&mut delegating).await;

    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", false))
        .await;
    assert_eq!(
        woken_with(
            &mut delegating,
            "the Report of the Watches' ending wakes the parent"
        )
        .await,
        [work_ended(child_id, WorkEnding::WatchesWokeNoOne)]
    );
    next_report_is_a_later_subagents(&mut delegating).await;

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn watches_the_parent_stops_itself_are_told_of_to_no_one() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-stopped", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = settled_watching(&mut delegating).await;

    let (answer, ()) = tokio::join!(delegating.client.stop_subagent(child_id), async {
        timeout(PROGRESS_DEADLINE, child_provider.next_watches_stop())
            .await
            .expect("the Watch stop reaches the Subagent's own Provider")
            .succeed();
    });
    assert_eq!(answer["stopped"], json!(false), "{answer}");
    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", false))
        .await;
    read_until(
        &descriptor,
        child_id,
        "the Subagent stops Monitoring",
        |snapshot| snapshot.monitoring_since().is_none(),
    )
    .await;
    next_report_is_a_later_subagents(&mut delegating).await;

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_continuation_a_grandchilds_report_wakes_is_reported() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-grandchild", None).await;
    let descriptor = delegating.descriptor.clone();
    let child_id = delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (mut child_provider, child_handoff) =
        run_handed_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    let grandchild_id = child_client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (grandchild_provider, _) =
        run_child(&mut delegating.hosted.claude, haiku_selection()).await;
    settle_callers_turn(&delegating, "the parent settles while its Subagent works").await;

    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let reports = woken_with(
        &mut delegating,
        "the Subagent's Turn's Report wakes the parent",
    )
    .await;
    assert_eq!(reports.len(), 1, "{reports:?}");
    let report = as_subagent(&reports[0]);
    assert_eq!(report.stretch, SubagentStretch::Delegated);
    assert_eq!(
        report.left_running.subagents,
        ["Researcher"],
        "the Report names the Subagent it delegated to, still working"
    );
    assert!(report.promises_another());

    // The grandchild settles, and its Report wakes the Subagent into a
    // Continuation of its own Session.
    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let woken = timeout(PROGRESS_DEADLINE, child_provider.next_turn())
        .await
        .expect("the grandchild's Report wakes the Subagent");
    assert_eq!(
        woken
            .reports()
            .iter()
            .map(|report| as_subagent(report).subagent)
            .collect::<Vec<_>>(),
        [grandchild_id]
    );
    woken.succeed();
    say(
        &descriptor,
        child_id,
        &child_provider,
        "Folded the review in.",
    )
    .await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let child = settled_turn(&descriptor, child_id, 1).await;

    assert_eq!(
        woken_with(
            &mut delegating,
            "the Continuation's Report wakes the parent"
        )
        .await,
        [continuation_report(
            &child,
            1,
            Some("Folded the review in."),
            &[]
        )]
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_resume_while_the_earlier_delegations_watch_runs_on_reports_it_and_its_continuation() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-resume", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = settled_watching(&mut delegating).await;

    let answer = delegating
        .client
        .send_to_subagent(child_id, "Now fix the lint.")
        .await;
    assert_eq!(answer["delivered"], json!("resumed"), "{answer}");
    timeout(PROGRESS_DEADLINE, child_provider.next_turn())
        .await
        .expect("the resume reaches the Subagent's Provider")
        .succeed();
    say(&descriptor, child_id, &child_provider, "The lint is fixed.").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    settled_turn(&descriptor, child_id, 1).await;
    let caller = read_until(
        &descriptor,
        delegating.caller,
        "the resume's row settles",
        |snapshot| {
            snapshot
                .activities
                .iter()
                .filter(|activity| {
                    matches!(activity, Activity::Subagent { status, .. } if *status == ActivityStatus::Completed)
                })
                .count()
                == 2
        },
    )
    .await;
    let reports = woken_with(&mut delegating, "the resume's Report wakes the parent").await;
    let resumed = row_for_latest(&caller, child_id);
    let Report::Subagent(expected) = report_of_row(resumed, child_id, Some("The lint is fixed."))
    else {
        unreachable!()
    };
    assert_eq!(
        reports,
        [Report::from(expected.left_working(
            SubagentStretch::Delegated,
            LeftRunning {
                watches: vec!["cargo test".to_owned()],
                ..LeftRunning::default()
            }
        ))],
        "the Watch the earlier Delegation left runs on, and is named"
    );

    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", true))
        .await;
    say(&descriptor, child_id, &child_provider, "The tests pass.").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let child = settled_turn(&descriptor, child_id, 2).await;
    assert_eq!(
        woken_with(
            &mut delegating,
            "the Watch's Continuation's Report wakes the parent"
        )
        .await,
        [continuation_report(&child, 2, Some("The tests pass."), &[])]
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

/// The latest row `snapshot` holds for `child`.
fn row_for_latest(snapshot: &SessionSnapshot, child: SessionId) -> &Activity {
    snapshot
        .activities
        .iter()
        .rev()
        .find(|activity| matches!(activity, Activity::Subagent { session_id, .. } if *session_id == child))
        .expect("a row for the Subagent")
}

/// The Report of the completed stretch `row` stands for, with its final
/// Message `final_message`.
fn report_of_row(row: &Activity, child: SessionId, final_message: Option<&str>) -> Report {
    let Activity::Subagent { duration_ms, .. } = row else {
        unreachable!()
    };
    SubagentReport::new(
        child,
        "Researcher",
        SubagentReportOutcome::Completed,
        *duration_ms,
        final_message,
        None,
    )
    .into()
}

#[tokio::test]
async fn a_watch_heard_of_after_its_turn_settled_is_that_turns_delegated_work() {
    // Copilot tells of a Watch only after the Turn that started it is idle.
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-late-watch", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, child_provider) = spawn_working_child(&mut delegating).await;
    settle_callers_turn(&delegating, "the parent settles while its Subagent works").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let reports = woken_with(&mut delegating, "the Turn's Report wakes the parent").await;
    assert!(!as_subagent(&reports[0]).promises_another());

    child_provider
        .emit_and_wait_until_observed(watch_started("watch-tests", "cargo test"))
        .await;
    read_until(
        &descriptor,
        child_id,
        "the Subagent Monitors the Watch",
        |snapshot| snapshot.monitoring_since().is_some(),
    )
    .await;
    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", false))
        .await;
    assert_eq!(
        woken_with(
            &mut delegating,
            "the Report of the Watch's ending wakes the parent"
        )
        .await,
        [work_ended(child_id, WorkEnding::WatchesWokeNoOne)],
        "the Watch was the settled Turn's, and so the parent's to be told of"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_monitoring_subagent_reads_what_still_runs_and_is_waited_on_until_nothing_more_is_owed() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-wait", None).await;
    let (child_id, child_provider) = settled_watching(&mut delegating).await;

    let reading = delegating.client.read_subagent(child_id).await;
    assert_eq!(
        reading["status"],
        json!("completed"),
        "status is the latest stretch's outcome: {reading}"
    );
    assert_eq!(
        reading["still_running"],
        json!({ "watches": ["cargo test"], "subagents": [], "moving": false, "queued_delegations": 0 }),
        "and what of the work still runs is read beside it: {reading}"
    );

    // With the Watch live, more is owed of the Subagent's work, so neither
    // a wait naming it nor one naming none answers before its timeout.
    for arguments in [
        json!({ "ids": [child_id], "timeout_seconds": 10 }),
        json!({ "timeout_seconds": 10 }),
    ] {
        assert_eq!(
            delegating.client.wait_subagents(arguments.clone()).await,
            json!({ "settled": [], "timed_out": true, "timeout_seconds": 10 }),
            "{arguments}"
        );
    }

    // A wait answers once the Watch ends and nothing more is owed.
    let (progress_seen, mut progress) = tokio::sync::mpsc::unbounded_channel();
    let (observed, ()) = tokio::join!(
        delegating.client.wait_subagents_observing(
            json!({ "ids": [child_id], "timeout_seconds": 600 }),
            "wait-on-watch",
            &progress_seen,
        ),
        async {
            timeout(PROGRESS_DEADLINE, progress.recv())
                .await
                .expect("the wait begins waiting");
            child_provider
                .emit_and_wait_until_observed(watch_settled("watch-tests", false))
                .await;
        }
    );
    let answer = observed.answer("wait_subagents");
    assert_eq!(answer["timed_out"], json!(false), "{answer}");
    assert_eq!(
        answer["settled"][0]["session_id"],
        json!(child_id),
        "{answer}"
    );
    assert_eq!(
        answer["settled"][0]["still_running"],
        json!({ "watches": [], "subagents": [], "moving": false, "queued_delegations": 0 }),
        "{answer}"
    );
    assert_eq!(
        woken_with(
            &mut delegating,
            "the Report of the Watch's ending wakes the parent"
        )
        .await,
        [work_ended(child_id, WorkEnding::WatchesWokeNoOne)]
    );
    assert_eq!(
        delegating
            .client
            .wait_subagents(json!({ "timeout_seconds": 10 }))
            .await["settled"],
        json!([]),
        "a wait naming none finds nothing more to wait on"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_subagent_its_subagent_delegates_to_once_its_turn_settled_carries_the_work_on() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-late-spawn", None).await;
    let descriptor = delegating.descriptor.clone();
    let child_id = delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (mut child_provider, child_handoff) =
        run_handed_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    settle_callers_turn(&delegating, "the parent settles while its Subagent works").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let reports = woken_with(
        &mut delegating,
        "the Subagent's Turn's Report wakes the parent",
    )
    .await;
    assert!(!as_subagent(&reports[0]).promises_another());

    // The Subagent's Provider works on past its Turn and delegates, which a
    // Continuation begun only to hold the row stands for.
    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    let grandchild_id = child_client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (grandchild_provider, _) =
        run_child(&mut delegating.hosted.claude, haiku_selection()).await;
    assert_eq!(
        delegating.client.read_subagent(child_id).await["still_running"],
        json!({
            "watches": [],
            "subagents": [{ "session_id": grandchild_id, "name": "Researcher" }],
            "moving": false,
            "queued_delegations": 0,
        }),
        "the Subagent it delegated to is the work's"
    );
    assert_eq!(
        delegating
            .client
            .wait_subagents(json!({ "ids": [child_id], "timeout_seconds": 10 }))
            .await["timed_out"],
        json!(true),
        "and more is owed of it while that works"
    );

    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    timeout(PROGRESS_DEADLINE, child_provider.next_turn())
        .await
        .expect("the grandchild's Report wakes the Subagent")
        .succeed();
    say(
        &descriptor,
        child_id,
        &child_provider,
        "Folded the review in.",
    )
    .await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let child = read_until(
        &descriptor,
        child_id,
        "the Continuation settles",
        |snapshot| {
            snapshot.turns.last().is_some_and(|turn| {
                turn.status == TurnStatus::Completed && held_in_turn(snapshot, turn.id)
            })
        },
    )
    .await;
    let index = child.turns.len() - 1;
    assert_eq!(
        woken_with(
            &mut delegating,
            "the Continuation's Report wakes the parent"
        )
        .await,
        [continuation_report(
            &child,
            index,
            Some("Folded the review in."),
            &[]
        )]
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

/// Whether anything the Agent wrote stands in `snapshot`'s Turn `turn_id`.
fn held_in_turn(snapshot: &SessionSnapshot, turn_id: shaman::protocol::TurnId) -> bool {
    snapshot
        .messages
        .iter()
        .any(|message| message.turn_id == turn_id && message.role == MessageRole::Agent)
}

#[tokio::test]
async fn a_watch_heard_of_once_a_continuation_of_the_work_settled_is_the_works() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(
        state_dir.path(),
        "broker-continuation-late-watch-after",
        None,
    )
    .await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, child_provider) = settled_watching(&mut delegating).await;
    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", true))
        .await;
    say(&descriptor, child_id, &child_provider, "The tests pass.").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    settled_turn(&descriptor, child_id, 1).await;
    woken_with(
        &mut delegating,
        "the Continuation's Report wakes the parent",
    )
    .await;

    // Its Provider tells only now of a Watch the Continuation started.
    child_provider
        .emit_and_wait_until_observed(watch_started("watch-lint", "cargo clippy"))
        .await;
    assert_eq!(
        delegating.client.read_subagent(child_id).await["still_running"]["watches"],
        json!(["cargo clippy"])
    );
    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-lint", false))
        .await;
    assert_eq!(
        woken_with(
            &mut delegating,
            "the Report of the Watch's ending wakes the parent"
        )
        .await,
        [work_ended(child_id, WorkEnding::WatchesWokeNoOne)]
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn watches_an_interrupt_of_the_parent_stops_are_told_of_to_no_one() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating =
        delegating(state_dir.path(), "broker-continuation-interrupted", None).await;
    let descriptor = delegating.descriptor.clone();
    let (child_id, mut child_provider) = settled_watching(&mut delegating).await;

    // The parent is Monitoring its Subagent's Watch alone, so interrupting
    // it stops that Watch, through the Subagent's own Provider.
    let (response, ()) = tokio::join!(
        super::stops::interrupt(&descriptor, delegating.caller),
        async {
            timeout(PROGRESS_DEADLINE, child_provider.next_watches_stop())
                .await
                .expect("the Watch stop reaches the Subagent's own Provider")
                .succeed();
        }
    );
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    child_provider
        .emit_and_wait_until_observed(watch_settled("watch-tests", false))
        .await;
    read_until(
        &descriptor,
        child_id,
        "the Subagent stops Monitoring",
        |snapshot| snapshot.monitoring_since().is_none(),
    )
    .await;
    next_report_is_a_later_subagents(&mut delegating).await;

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

/// Takes up the steer a Report delivers into `provider`'s working Turn.
async fn steered(provider: &mut ControlledProviderSession, what: &str) {
    timeout(PROGRESS_DEADLINE, provider.next_steer())
        .await
        .unwrap_or_else(|_| panic!("{what}"))
        .succeed();
}

#[tokio::test]
async fn a_subagent_reads_and_is_waited_on_by_each_delegating_agent_as_its_own_work_stands() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-readers", None).await;
    let descriptor = delegating.descriptor.clone();
    delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (mut child_provider, child_handoff) =
        run_handed_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    let grandchild_id = child_client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (mut grandchild_provider, _) =
        run_child(&mut delegating.hosted.claude, haiku_selection()).await;
    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    steered(
        &mut child_provider,
        "the grandchild's Report steers the Subagent",
    )
    .await;
    settled_turn(&descriptor, grandchild_id, 0).await;

    // The top-level Agent resumes the grandchild itself, and that stretch
    // leaves a Watch running: its work, not the Subagent's that spawned it.
    let answer = delegating
        .client
        .send_to_subagent(grandchild_id, "Now run the tests.")
        .await;
    assert_eq!(answer["delivered"], json!("resumed"), "{answer}");
    timeout(PROGRESS_DEADLINE, grandchild_provider.next_turn())
        .await
        .expect("the resume reaches the grandchild")
        .succeed();
    grandchild_provider
        .emit_and_wait_until_observed(watch_started("watch-tests", "cargo test"))
        .await;
    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    steered(
        &mut delegating.caller_provider,
        "the resume's Report steers the top-level Agent",
    )
    .await;
    settled_turn(&descriptor, grandchild_id, 1).await;

    assert_eq!(
        delegating.client.read_subagent(grandchild_id).await["still_running"]["watches"],
        json!(["cargo test"]),
        "the Agent whose work left the Watch reads it"
    );
    assert_eq!(
        child_client.read_subagent(grandchild_id).await["still_running"]["watches"],
        json!([]),
        "the one whose work it is not reads nothing of it"
    );
    assert_eq!(
        child_client
            .wait_subagents(json!({ "ids": [grandchild_id], "timeout_seconds": 10 }))
            .await["settled"][0]["session_id"],
        json!(grandchild_id),
        "nor waits on it"
    );
    assert_eq!(
        delegating
            .client
            .wait_subagents(json!({ "ids": [grandchild_id], "timeout_seconds": 10 }))
            .await["timed_out"],
        json!(true),
        "while the Agent owed it does"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_grandchilds_report_that_can_wake_no_one_leaves_nothing_more_owed() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    let mut delegating = delegating(
        state_dir.path(),
        "broker-continuation-no-wake",
        Some(config_dir.path()),
    )
    .await;
    let descriptor = delegating.descriptor.clone();
    let child_id = delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (child_provider, child_handoff) =
        run_handed_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    child_client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (grandchild_provider, _) =
        run_child(&mut delegating.hosted.claude, haiku_selection()).await;
    settle_callers_turn(&delegating, "the parent settles while its Subagent works").await;
    child_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let reports = woken_with(
        &mut delegating,
        "the Subagent's Turn's Report wakes the parent",
    )
    .await;
    assert!(as_subagent(&reports[0]).promises_another());

    // The user turns the Subagent's Provider off: no Turn begins on it, so
    // the grandchild's Report waits for the Subagent's next Turn.
    mutate_setting(
        &descriptor,
        SettingMutation::ProviderCodexEnabled { value: Some(false) },
    )
    .await;
    grandchild_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    assert_eq!(
        woken_with(&mut delegating, "the parent is told nothing more is owed").await,
        [work_ended(child_id, WorkEnding::SubagentsWakeNoOne)]
    );
    assert_eq!(
        delegating
            .client
            .wait_subagents(json!({ "ids": [child_id], "timeout_seconds": 10 }))
            .await["settled"][0]["session_id"],
        json!(child_id),
        "and a wait answers"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_subagent_still_working_reads_the_subagents_it_delegated_to_as_running() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(state_dir.path(), "broker-continuation-mid-turn", None).await;
    let child_id = delegating
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (_child_provider, child_handoff) =
        run_handed_child(&mut delegating.hosted.codex, codex_selection("high")).await;
    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    let grandchild_id = child_client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (_grandchild_provider, _) =
        run_child(&mut delegating.hosted.claude, haiku_selection()).await;

    let reading = delegating.client.read_subagent(child_id).await;
    assert_eq!(reading["status"], json!("working"), "{reading}");
    assert_eq!(
        reading["still_running"]["subagents"],
        json!([{ "session_id": grandchild_id, "name": "Researcher" }]),
        "the Subagent its working Turn set working runs on: {reading}"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}
