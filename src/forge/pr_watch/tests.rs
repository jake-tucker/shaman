use super::*;

/// When every Watch here started.
const STARTED: u64 = 1_000_000_000;
const MINUTE: u64 = 60_000;

fn at(minutes: u64) -> SessionTimestamp {
    SessionTimestamp(STARTED + minutes * MINUTE)
}

/// A Watch past its baseline, having seen nothing.
fn watch() -> PullRequestWatch {
    PullRequestWatch {
        awaiting_baseline: None,
        ..fresh()
    }
}

/// A Watch just started.
fn fresh() -> PullRequestWatch {
    PullRequestWatch::starting(at(0), PullRequestWatchUntil::Checks, None, false)
}

/// A Watch started as checks were seen running.
fn fresh_seen_running() -> PullRequestWatch {
    PullRequestWatch::starting(at(0), PullRequestWatchUntil::Checks, None, true)
}

fn check(name: &str, status: CheckStatus) -> WatchedCheck {
    WatchedCheck {
        name: name.to_owned(),
        status,
        url: Some(format!("https://ci.example/{name}")),
        required: false,
        run: None,
    }
}

fn required(name: &str, status: CheckStatus) -> WatchedCheck {
    WatchedCheck {
        required: true,
        run: None,
        ..check(name, status)
    }
}

fn run(id: u32) -> String {
    format!("https://github.com/o/r/actions/runs/{id}")
}

fn gated(name: &str, url: Option<String>) -> WatchedCheck {
    WatchedCheck {
        url,
        ..check(name, ActionRequired)
    }
}

fn read(checks: &[WatchedCheck]) -> WatchedPullRequest {
    WatchedPullRequest {
        head_sha: Some("aaaaaaaaaa".into()),
        checks: checks.to_vec(),
        approvals_unread: false,
        mergeability: PullRequestMergeability::Mergeable,
        rebase_required: Some(false),
        queue_removal: None,
        author: Some("agent-user".into()),
        viewer: Some("agent-user".into()),
    }
}

/// `read`, of the next head pushed.
fn pushed(read: WatchedPullRequest) -> WatchedPullRequest {
    WatchedPullRequest {
        head_sha: Some("bbbbbbbbbb".into()),
        ..read
    }
}

fn unread(read: WatchedPullRequest) -> WatchedPullRequest {
    WatchedPullRequest {
        approvals_unread: true,
        ..read
    }
}

fn remark(login: &str, minutes: u64) -> Remark {
    Remark {
        id: format!("{login}-{minutes}"),
        author: Some(login.to_owned()),
        body: "Please rename this.".into(),
        created_at: at(minutes),
        edited_at: None,
        url: Some(format!("https://github.com/o/r/pull/1#{login}")),
        path: Some("src/index.ts".into()),
        review_state: None,
    }
}

/// `watch` reading `read` as it began, with nothing said.
fn look(watch: &PullRequestWatch, read: &WatchedPullRequest) -> WatchReading {
    evaluate(watch, read, Some(&[]), at(0))
}

/// What `watch` is told of `read`, and what it remembers after.
fn changes(watch: &PullRequestWatch, read: &WatchedPullRequest) -> Vec<WatchChange> {
    look(watch, read).changes
}

fn passed(count: usize, required: bool) -> WatchChange {
    WatchChange::ChecksPassed { count, required }
}

use CheckStatus::{ActionRequired, Failure, Pending, Skipped, Success};
use WatchChange::{ChecksAwaitingApproval, ChecksFailed, Remarks};

#[test]
fn checks_already_passed_are_taken_in_and_told_again_only_past_a_failure_or_a_push() {
    for is_required in [false, true] {
        let test = |status| WatchedCheck {
            required: is_required,
            run: None,
            ..check("test", status)
        };
        let green = read(&[test(Success)]);
        let baseline = look(&fresh(), &green);
        assert_eq!(baseline.changes, []);
        assert_eq!(baseline.next.head_sha, green.head_sha);
        assert!(baseline.next.passed && baseline.next.awaiting_baseline.is_none());
        assert_eq!(baseline.next.checks_pending, Some(false));
        assert_eq!(changes(&baseline.next, &green), []);
        let pending = look(&baseline.next, &read(&[test(Pending)]));
        assert_eq!(pending.changes, []);
        let failed = look(&pending.next, &read(&[test(Failure)]));
        assert_eq!(failed.changes, [ChecksFailed(vec![test(Failure)])]);
        let again = look(&failed.next, &green);
        assert_eq!(again.changes, [passed(1, is_required)]);
        assert_eq!(
            changes(&again.next, &pushed(green.clone())),
            [passed(1, is_required)]
        );
    }
}

#[test]
fn checks_running_as_it_started_that_settle_by_the_first_read_are_told_once() {
    for is_required in [false, true] {
        let green = read(&[WatchedCheck {
            required: is_required,
            run: None,
            ..check("test", Success)
        }]);
        for baseline in [Baseline::All, Baseline::Checks] {
            let watch = PullRequestWatch {
                awaiting_baseline: Some(baseline),
                ..fresh_seen_running()
            };
            let first = look(&watch, &green);
            assert_eq!(first.changes, [passed(1, is_required)]);
            assert_eq!(first.next.checks_pending, Some(false));
            assert_eq!(changes(&first.next, &green), []);
        }
    }
    // Red is news too, but only where they were seen running.
    let red = read(&[check("lint", Failure), check("test", Pending)]);
    let first = look(&fresh_seen_running(), &red);
    assert_eq!(first.changes, [ChecksFailed(vec![check("lint", Failure)])]);
    assert_eq!(
        changes(
            &first.next,
            &read(&[check("lint", Failure), check("test", Success)])
        ),
        [WatchChange::ChecksFinished {
            passed: 1,
            failing: vec![check("lint", Failure)]
        }]
    );
    assert_eq!(changes(&fresh(), &red), []);
}

#[test]
fn a_gate_already_passed_is_not_told_while_optional_checks_seen_running_still_run() {
    let early = read(&[required("test", Success), check("advisory", Pending)]);
    let first = look(&fresh_seen_running(), &early);
    assert_eq!(first.changes, []);
    let green = read(&[required("test", Success), check("advisory", Success)]);
    let finished = look(&first.next, &green);
    assert_eq!(finished.changes, [passed(2, false)]);
    assert_eq!(changes(&finished.next, &green), []);
}

#[test]
fn what_already_stood_is_taken_in_and_what_comes_after_is_told() {
    let broken = WatchedPullRequest {
        mergeability: PullRequestMergeability::Conflicting,
        rebase_required: Some(true),
        ..read(&[check("lint", Failure), check("test", Pending)])
    };
    let baseline = look(&fresh(), &broken);
    assert_eq!(baseline.changes, []);
    assert_eq!(baseline.next.failed_checks, ["lint"]);
    assert!(baseline.next.conflicting);
    assert_eq!(baseline.next.rebase_required, Some(true));
    assert_eq!(changes(&baseline.next, &broken), []);
    let all_failed = [check("lint", Failure), check("test", Failure)];
    let failed = look(
        &baseline.next,
        &WatchedPullRequest {
            checks: all_failed.to_vec(),
            ..broken.clone()
        },
    );
    assert_eq!(
        failed.changes,
        [
            ChecksFailed(vec![check("test", Failure)]),
            WatchChange::ChecksFinished {
                passed: 0,
                failing: all_failed.to_vec()
            }
        ]
    );
    let clean = look(
        &failed.next,
        &read(&[check("lint", Success), check("test", Pending)]),
    );
    assert_eq!(clean.changes, []);
    assert_eq!(
        changes(&clean.next, &broken),
        [
            ChecksFailed(vec![check("lint", Failure)]),
            WatchChange::Conflicting,
            WatchChange::NeedsRebase
        ]
    );
}

#[test]
fn a_first_read_that_could_not_show_the_checks_leaves_them_to_the_next() {
    let partial = look(
        &fresh_seen_running(),
        &unread(read(&[check("lint", Success)])),
    );
    assert_eq!(partial.changes, []);
    assert_eq!(partial.next.awaiting_baseline, Some(Baseline::Checks));
    let whole = read(&[check("lint", Success), check("gated", Failure)]);
    assert_eq!(
        changes(&partial.next, &whole),
        [ChecksFailed(vec![check("gated", Failure)])]
    );
    // Not seen running, what the next read finds is still the baseline.
    let partial = look(&fresh(), &unread(read(&[check("bot", Success)])));
    for checks in [
        vec![check("bot", Success)],
        vec![check("bot", Success), gated("CI", Some(run(1)))],
    ] {
        assert_eq!(changes(&partial.next, &read(&checks)), []);
    }
    // So is what a read naming no head and no checks leaves.
    let headless = WatchedPullRequest {
        head_sha: None,
        ..read(&[])
    };
    let first = look(&fresh(), &headless);
    assert_eq!(first.next.awaiting_baseline, Some(Baseline::Checks));
}

#[test]
fn a_head_not_named_by_one_read_is_the_one_last_known() {
    let headless = |checks: &[WatchedCheck]| WatchedPullRequest {
        head_sha: None,
        ..read(checks)
    };
    let waiting = look(&fresh(), &headless(&[check("test", Pending)]));
    assert_eq!(
        changes(&waiting.next, &read(&[check("test", Failure)])),
        [ChecksFailed(vec![check("test", Failure)])]
    );
    let green = [check("test", Success)];
    let known = look(&look(&fresh(), &headless(&green)).next, &read(&green));
    assert_eq!(known.changes, []);
    let unknown = look(&known.next, &headless(&green));
    assert_eq!(unknown.next.head_sha.as_deref(), Some("aaaaaaaaaa"));
    assert_eq!(
        changes(&unknown.next, &pushed(read(&green))),
        [passed(1, false)]
    );
}

#[test]
fn checks_that_appear_after_a_first_read_with_none_are_told() {
    let empty = look(&fresh(), &read(&[]));
    assert_eq!(empty.changes, []);
    assert_eq!(empty.next.awaiting_baseline, None);
    assert_eq!(empty.next.checks_pending, Some(true));
    assert_eq!(
        changes(&empty.next, &read(&[check("test", Success)])),
        [passed(1, false)]
    );
    assert_eq!(
        changes(&empty.next, &read(&[check("test", Failure)])),
        [ChecksFailed(vec![check("test", Failure)])]
    );
}

#[test]
fn an_approval_waited_for_is_told_once_and_waited_for_until_its_run_finishes() {
    let bot = check("bot", Success);
    let approval = gated("CI", Some(run(1)));
    assert_eq!(
        changes(&fresh(), &read(std::slice::from_ref(&approval))),
        []
    );
    let waiting = read(&[bot.clone(), approval.clone()]);
    let first = look(&watch(), &waiting);
    assert_eq!(
        first.changes,
        [ChecksAwaitingApproval(vec![approval.clone()])]
    );
    assert_eq!(first.next.checks_pending, Some(false));
    // A read may leave the run out while the rest of the checks are there.
    let missing = look(&first.next, &read(std::slice::from_ref(&bot)));
    assert_eq!(missing.changes, []);
    assert!(!missing.next.passed);
    assert_eq!(changes(&missing.next, &waiting), []);
    let another = gated("Preview", Some(run(2)));
    assert_eq!(
        changes(&missing.next, &read(&[bot.clone(), approval, another])),
        []
    );
    // A push waits for nothing of the head before it.
    assert_eq!(
        changes(&missing.next, &pushed(read(std::slice::from_ref(&bot)))),
        [passed(1, false)]
    );
    // Approved, the run's jobs have names of their own, under its URL.
    let job = |name: &str, status, run_url: Option<String>| WatchedCheck {
        url: run_url,
        ..check(name, status)
    };
    let gate = required("bot", Success);
    let lint = job("lint", Success, Some(format!("{}/job/7", run(1))));
    let mut held = missing.next.clone();
    // Its own job, one of another run that may hide it, and one with no URL
    // each keep it waited for.
    for url in [
        Some(format!("{}/job/8", run(1))),
        Some(format!("{}/job/9", run(2))),
        None,
    ] {
        let running = look(
            &held,
            &read(&[gate.clone(), lint.clone(), job("test", Pending, url)]),
        );
        assert_eq!(running.changes, []);
        assert_eq!(running.next.awaiting_approval, [run(1)]);
        held = running.next;
    }
    // Another service's cannot hide one.
    let elsewhere = job("test", Pending, Some("https://ci.example/test".into()));
    let advisory = look(&held, &read(&[gate.clone(), lint.clone(), elsewhere]));
    assert_eq!(advisory.changes, [passed(1, true)]);
    assert!(advisory.next.awaiting_approval.is_empty());
    let done = read(&[gate, lint, job("test", Success, Some(run(1)))]);
    let finished = look(&held, &done);
    assert_eq!(finished.changes, [passed(1, true)]);
    assert_eq!(changes(&finished.next, &done), []);
}

#[test]
fn an_approval_with_no_run_is_waited_for_by_name() {
    let bot = check("bot", Success);
    let unnamed = gated("Docs", None);
    let first = look(&watch(), &read(&[bot.clone(), unnamed.clone()]));
    assert_eq!(
        first.changes,
        [ChecksAwaitingApproval(vec![unnamed.clone()])]
    );
    let dropped = look(&first.next, &read(std::slice::from_ref(&bot)));
    assert_eq!(dropped.changes, []);
    assert_eq!(dropped.next.awaiting_approval, ["Docs"]);
    let pending = look(
        &dropped.next,
        &read(&[
            required("bot", Success),
            WatchedCheck {
                status: Pending,
                ..unnamed.clone()
            },
        ]),
    );
    assert_eq!(pending.changes, []);
    let done = read(&[
        bot,
        WatchedCheck {
            status: Success,
            ..unnamed
        },
    ]);
    let finished = look(&pending.next, &done);
    assert_eq!(finished.changes, [passed(2, false)]);
    assert_eq!(changes(&finished.next, &done), []);
}

#[test]
fn checks_neither_pass_nor_are_missing_while_approvals_cannot_be_read() {
    let bot = check("bot", Success);
    let first = look(&watch(), &unread(read(std::slice::from_ref(&bot))));
    assert_eq!(first.changes, []);
    assert!(!first.next.passed);
    assert_eq!(
        changes(&first.next, &read(std::slice::from_ref(&bot))),
        [passed(1, false)]
    );
    let unknown = unread(read(&[]));
    let hour = evaluate(&look(&fresh(), &unknown).next, &unknown, Some(&[]), at(60));
    assert_eq!(hour.changes, []);
    assert_eq!(
        evaluate(&hour.next, &read(&[]), Some(&[]), at(60)).changes,
        [WatchChange::NoChecks { minutes: 60 }]
    );
}

#[test]
fn each_failure_is_told_at_once_and_one_wake_more_is_owed_once_all_have_finished() {
    let failing = [check("labels", Failure), check("test", Pending)];
    let first = look(&watch(), &read(&failing));
    assert_eq!(
        first.changes,
        [ChecksFailed(vec![check("labels", Failure)])]
    );
    assert_eq!(changes(&first.next, &read(&failing)), []);
    let done = read(&[check("labels", Failure), check("test", Skipped)]);
    let finished = look(&first.next, &done);
    let told = WatchChange::ChecksFinished {
        passed: 0,
        failing: vec![check("labels", Failure)],
    };
    assert_eq!(finished.changes, std::slice::from_ref(&told));
    assert_eq!(changes(&finished.next, &done), []);
    // What other checks do later is no news.
    let mut more = done.checks.clone();
    more.push(check("bot", Pending));
    let churn = look(&finished.next, &read(&more));
    assert_eq!(churn.changes, []);
    *more.last_mut().unwrap() = check("bot", Success);
    assert_eq!(changes(&churn.next, &read(&more)), []);
    // A Watch that started past the failure is owed it all the same.
    let late = look(&fresh(), &read(&failing));
    assert_eq!(late.changes, []);
    assert_eq!(changes(&late.next, &done), [told]);
}

#[test]
fn a_rerun_that_finishes_while_another_check_still_fails_is_told() {
    let both = read(&[check("labels", Failure), check("test", Failure)]);
    let failed = look(&watch(), &both);
    assert_eq!(failed.changes.len(), 1);
    assert_eq!(changes(&failed.next, &both), []);
    let recovered = read(&[check("labels", Failure), check("test", Success)]);
    let told = [WatchChange::ChecksFinished {
        passed: 1,
        failing: vec![check("labels", Failure)],
    }];
    let rerun = look(
        &failed.next,
        &read(&[check("labels", Failure), check("test", Pending)]),
    );
    assert_eq!(rerun.changes, []);
    assert_eq!(changes(&rerun.next, &recovered), told);
    // Begun and ended between two reads, it is the same news.
    assert_eq!(changes(&failed.next, &recovered), told);
    assert_eq!(
        changes(&rerun.next, &pushed(recovered)),
        [ChecksFailed(vec![check("labels", Failure)])]
    );
    // A host that listed no checks for once ran nothing again.
    let blank = look(&failed.next, &read(&[]));
    assert_eq!(changes(&blank.next, &both), []);
}

#[test]
fn required_checks_passing_is_told_early_and_the_rest_settling_once() {
    let early = read(&[required("test", Success), check("e2e", Pending)]);
    let first = look(&watch(), &early);
    assert_eq!(first.changes, [passed(1, true)]);
    assert_eq!(first.next.owed_checks, ["e2e"]);
    // Checks still run, so it still holds.
    assert_eq!(first.next.checks_pending, Some(true));
    assert_eq!(changes(&first.next, &early), []);
    let done = read(&[required("test", Success), check("e2e", Success)]);
    let last = look(&first.next, &done);
    assert_eq!(last.changes, [passed(2, false)]);
    assert_eq!(changes(&last.next, &done), []);
    let mut later = done.checks.clone();
    later.push(check("bot", Pending));
    let churn = look(&last.next, &read(&later));
    assert_eq!(churn.changes, []);
    *later.last_mut().unwrap() = check("bot", Success);
    assert_eq!(changes(&churn.next, &read(&later)), []);
    // One since required is told as the gate's, once.
    let promoted = read(&[required("test", Success), required("e2e", Success)]);
    let gate = look(&first.next, &promoted);
    assert_eq!(gate.changes, [passed(2, true)]);
    assert_eq!(changes(&gate.next, &promoted), []);
    // None is told early where none is required.
    let plain = read(&[check("test", Success), check("bot", Pending)]);
    assert_eq!(changes(&watch(), &plain), []);
}

#[test]
fn an_optional_check_owed_that_fails_is_told_and_then_its_recovery() {
    let with = |status| read(&[required("test", Success), check("e2e", status)]);
    let first = look(&watch(), &with(Pending));
    let failed = look(&first.next, &with(Failure));
    assert_eq!(failed.changes, [ChecksFailed(vec![check("e2e", Failure)])]);
    let repeated = look(&failed.next, &with(Failure));
    assert_eq!(repeated.changes, []);
    let recovered = look(&repeated.next, &with(Success));
    assert_eq!(recovered.changes, [passed(2, false)]);
    assert_eq!(changes(&recovered.next, &with(Success)), []);
}

#[test]
fn a_push_owes_nothing_of_the_head_before_it() {
    let early = read(&[required("test", Success), check("e2e", Pending)]);
    let first = look(&watch(), &early);
    let blank = look(&first.next, &pushed(read(&[])));
    assert_eq!(blank.changes, []);
    assert!(blank.next.owed_checks.is_empty());
    let green = look(&blank.next, &pushed(read(&[required("test", Success)])));
    assert_eq!(green.changes, [passed(1, true)]);
    let late = pushed(read(&[required("test", Success), check("e2e", Success)]));
    assert_eq!(changes(&green.next, &late), []);
}

#[test]
fn a_check_first_seen_already_passed_is_told_but_a_list_that_varies_is_not() {
    let one = read(&[check("test", Success)]);
    let both = read(&[check("test", Success), check("e2e", Success)]);
    let first = look(&watch(), &one);
    assert_eq!(first.changes, [passed(1, false)]);
    let second = look(&first.next, &both);
    assert_eq!(second.changes, [passed(2, false)]);
    let fewer = look(&second.next, &one);
    assert_eq!(fewer.changes, []);
    assert_eq!(changes(&fewer.next, &both), []);
}

#[test]
fn a_head_with_no_checks_for_a_quarter_of_an_hour_is_told_once_and_released() {
    for start in [fresh(), {
        let mut seen = watch();
        seen.head_sha = Some("0000000000".into());
        seen.checks_pending = Some(false);
        seen
    }] {
        let mut current = start;
        let mut told = Vec::new();
        for minute in (0..=60).step_by(5) {
            let reading = evaluate(&current, &read(&[]), Some(&[]), at(minute));
            told.extend(
                reading
                    .changes
                    .iter()
                    .cloned()
                    .map(|change| (minute, change)),
            );
            current = reading.next;
            assert_eq!(current.holds(), minute < 15, "{minute}");
        }
        assert_eq!(told, [(15, WatchChange::NoChecks { minutes: 15 })]);
    }
    assert_eq!(NO_CHECKS_AFTER, Duration::from_secs(900));
}

#[test]
fn it_holds_until_every_check_finishes_or_until_merged() {
    let pending = |checks: &[WatchedCheck]| look(&watch(), &read(checks)).next;
    assert!(fresh().holds(), "a Watch holds until it has read anything");
    assert!(pending(&[required("test", Success), check("bot", Pending)]).holds());
    assert!(!pending(&[required("test", Success), check("bot", Failure)]).holds());
    assert!(!pending(&[check("deploy", ActionRequired)]).holds());
    let mut merged = pending(&[check("test", Success)]);
    assert!(!merged.holds());
    merged.until = PullRequestWatchUntil::Merged;
    assert!(merged.holds());
    // A read with no checks leaves what the last said.
    let quiet = look(&pending(&[check("test", Success)]), &read(&[]));
    assert_eq!(quiet.next.checks_pending, Some(false));
}

#[test]
fn remarks_by_others_since_it_started_are_told_once() {
    let said = [
        remark("agent-user", 5),
        remark("macroscope-app[bot]", 6),
        Remark {
            created_at: SessionTimestamp(STARTED - 1),
            ..remark("reviewer", 0)
        },
    ];
    let quiet = read(&[check("test", Pending)]);
    let first = evaluate(&fresh(), &quiet, Some(&said), at(7));
    assert_eq!(first.changes, [Remarks(vec![said[1].clone()])]);
    assert_eq!(first.next.remarks_through, at(6));
    assert_eq!(first.next.wakes, 1);
    assert_eq!(
        evaluate(&first.next, &quiet, Some(&said), at(8)).changes,
        []
    );
    // Not read whole, they wait for the read that is.
    let partial = evaluate(&watch(), &quiet, None, at(7));
    assert_eq!(partial.next.remarks_through, at(0));
    assert_eq!(
        evaluate(&partial.next, &quiet, Some(&said), at(8))
            .changes
            .len(),
        1
    );
    // The pull request's author is another, where the viewer is known.
    let theirs = WatchedPullRequest {
        author: Some("contributor".into()),
        ..quiet
    };
    let reply = [remark("contributor", 6)];
    assert_eq!(
        evaluate(&watch(), &theirs, Some(&reply), at(7))
            .changes
            .len(),
        1
    );
    let unknown = WatchedPullRequest {
        viewer: None,
        ..theirs
    };
    assert_eq!(
        evaluate(&watch(), &unknown, Some(&reply), at(7)).changes,
        []
    );
}

#[test]
fn remarks_at_one_moment_are_told_apart_by_id_and_an_edit_is_told_again() {
    let quiet = read(&[check("test", Pending)]);
    let tell =
        |watch: &PullRequestWatch, said: &[Remark]| evaluate(watch, &quiet, Some(said), at(9));
    let first = remark("reviewer", 6);
    let late = remark("bot", 6);
    let told = tell(&watch(), std::slice::from_ref(&first));
    let again = tell(&told.next, &[first.clone(), late.clone()]);
    assert_eq!(again.changes, [Remarks(vec![late.clone()])]);
    assert_eq!(again.next.remark_ids, [first.id.clone(), late.id]);
    let edited = Remark {
        edited_at: Some(at(8)),
        ..first
    };
    let edit = tell(&again.next, std::slice::from_ref(&edited));
    assert_eq!(edit.changes, [Remarks(vec![edited.clone()])]);
    assert_eq!(edit.next.remarks_through, at(8));
    assert_eq!(edit.next.remark_ids, std::slice::from_ref(&edited.id));
    assert_eq!(tell(&edit.next, &[edited]).changes, []);
}

/// A host stamps what is said to the second, by a clock of its own.
#[test]
fn a_remark_is_told_by_the_hosts_clock_from_the_second_the_watch_started_in() {
    let quiet = read(&[check("test", Pending)]);
    let start = |at| PullRequestWatch::starting(at, PullRequestWatchUntil::Checks, None, false);
    let said = [remark("reviewer", 0)];
    let told = |watch: &PullRequestWatch| evaluate(watch, &quiet, Some(&said), at(1));
    // Said a moment after a Watch that started within the same second.
    assert_eq!(
        told(&start(SessionTimestamp(STARTED + 900))).changes.len(),
        1
    );
    // This Server's clock runs ten minutes ahead of the host's.
    let mut ahead = start(at(10));
    assert_eq!(told(&ahead).changes, []);
    ahead.start_on_the_hosts_clock(SessionTimestamp(STARTED + 400));
    let first = told(&ahead);
    assert_eq!(first.changes, [Remarks(said.to_vec())]);
    // Once anything was read, only what is read moves it on.
    let mut next = first.next;
    next.start_on_the_hosts_clock(SessionTimestamp(0));
    assert_eq!(told(&next).changes, []);
    // A read that failed leaves it to be put right by the next.
    let unread = evaluate(&start(at(10)), &quiet, None, at(11)).next;
    assert!(!unread.remarks_read);
}

#[test]
fn ten_wakes_in_a_row_for_remarks_alone_end_it_and_any_other_news_counts_afresh() {
    let quiet = read(&[check("test", Pending)]);
    let mut current = look(&watch(), &quiet).next;
    for wake in 1..=u64::from(COMMENT_WAKES) {
        let reading = evaluate(&current, &quiet, Some(&[remark("bot", wake)]), at(wake));
        assert_eq!(reading.changes.len(), 1);
        assert_eq!(reading.exhausted, wake == 10, "{wake}");
        current = reading.next;
    }
    let tired = PullRequestWatch {
        wakes: COMMENT_WAKES - 1,
        remarks_through: at(0),
        ..current
    };
    let said = [remark("bot", 30)];
    let failed = read(&[check("test", Failure)]);
    let reading = evaluate(&tired, &failed, Some(&said), at(30));
    assert!(!reading.exhausted);
    assert_eq!((reading.changes.len(), reading.next.wakes), (2, 0));
    let reading = evaluate(&tired, &pushed(quiet), Some(&said), at(30));
    assert!(!reading.exhausted);
    assert_eq!(reading.next.wakes, 1);
}

fn coderabbit(status: &str, action: &str) -> String {
    format!(
        "<!-- coderabbit-ai-generated:v1 -->\n\n\
         <!-- This is an auto-generated reply by CodeRabbit -->\n\
         <details>\n<summary>{action}</summary>\n<dl>\n<dd>\n<br>\n\n{status}\n\n> Note: …\n\
         </dd>\n</dl>\n</details>"
    )
}

#[test]
fn coderabbit_saying_it_began_a_review_wakes_nothing_until_it_says_what_came_of_it() {
    let quiet = read(&[check("test", Pending)]);
    let tell =
        |watch: &PullRequestWatch, said: &[Remark]| evaluate(watch, &quiet, Some(said), at(9));
    let by = |login: &str, body: String| Remark {
        body,
        ..remark(login, 6)
    };
    for (login, body) in [
        (
            "coderabbitai[bot]",
            coderabbit("Review triggered.", "Action performed"),
        ),
        (
            "coderabbitai",
            coderabbit("Full review triggered.", "✅ Actions performed"),
        ),
    ] {
        let queued = by(login, body);
        let begun = tell(&watch(), std::slice::from_ref(&queued));
        assert_eq!(begun.changes, []);
        assert_eq!((begun.next.remarks_through, begun.next.wakes), (at(6), 0));
        let outcome = Remark {
            body: coderabbit("Review finished.", "Action performed"),
            edited_at: Some(at(7)),
            ..queued
        };
        assert_eq!(
            tell(&begun.next, std::slice::from_ref(&outcome)).changes,
            [Remarks(vec![outcome])]
        );
    }
    let triggered = coderabbit("Review triggered.", "Action performed");
    for (login, body) in [
        (
            "coderabbitai",
            coderabbit("Unable to review.", "Action not completed"),
        ),
        (
            "coderabbitai",
            coderabbit("Here is your answer.", "Action performed"),
        ),
        ("coderabbitai", "Review triggered.".to_owned()),
        ("other-bot[bot]", triggered.clone()),
        ("reviewer", triggered),
    ] {
        assert_eq!(tell(&watch(), &[by(login, body)]).changes.len(), 1);
    }
}

#[test]
fn a_conflict_is_told_once_until_it_is_resolved_or_a_push_leaves_it() {
    let with = |mergeability| WatchedPullRequest {
        mergeability,
        ..read(&[check("test", Pending)])
    };
    let conflicting = with(PullRequestMergeability::Conflicting);
    let first = look(&watch(), &conflicting);
    assert_eq!(first.changes, [WatchChange::Conflicting]);
    let computing = look(&first.next, &with(PullRequestMergeability::Computing));
    assert_eq!(changes(&computing.next, &conflicting), []);
    let clean = look(&first.next, &with(PullRequestMergeability::Mergeable));
    assert_eq!(
        changes(&clean.next, &conflicting),
        [WatchChange::Conflicting]
    );
    let computing = look(
        &first.next,
        &pushed(with(PullRequestMergeability::Computing)),
    );
    assert_eq!(
        changes(&computing.next, &pushed(conflicting)),
        [WatchChange::Conflicting]
    );
}

#[test]
fn a_rebase_wanted_is_told_once_for_each_head() {
    let with = |rebase_required| WatchedPullRequest {
        rebase_required,
        ..read(&[check("test", Pending)])
    };
    let behind = with(Some(true));
    let first = look(&watch(), &behind);
    assert_eq!(first.changes, [WatchChange::NeedsRebase]);
    let unknown = look(&first.next, &with(None));
    assert_eq!(changes(&unknown.next, &behind), []);
    let current = look(&first.next, &with(Some(false)));
    assert_eq!(changes(&current.next, &behind), [WatchChange::NeedsRebase]);
    assert_eq!(
        changes(&first.next, &pushed(behind)),
        [WatchChange::NeedsRebase]
    );
}

#[test]
fn each_removal_from_the_merge_queue_is_told_once_but_never_a_merge() {
    let removed = |id: &str, removed_at: u64, reason: &str| WatchedPullRequest {
        queue_removal: Some(QueueRemoval {
            id: id.to_owned(),
            removed_at: SessionTimestamp(removed_at),
            reason: Some(reason.to_owned()),
        }),
        ..read(&[check("test", Pending)])
    };
    let told = |reason: &str| {
        [WatchChange::MergeQueueRemoved {
            reason: Some(reason.to_owned()),
        }]
    };
    let quiet = look(&watch(), &read(&[check("test", Pending)])).next;
    // Once anything was read, ids tell, whatever the host's clock says.
    let dropped = removed("first", STARTED - 90_000, "CI failed");
    let first = look(&quiet, &dropped);
    assert_eq!(first.changes, told("CI failed"));
    assert_eq!(changes(&first.next, &dropped), []);
    let unsaid = look(&first.next, &read(&[check("test", Pending)]));
    assert_eq!(changes(&unsaid.next, &dropped), []);
    let again = removed("second", STARTED, "Merge conflict");
    assert_eq!(changes(&first.next, &again), told("Merge conflict"));
    // On the first read, one from before it started is taken in.
    let started = PullRequestWatch::starting(
        SessionTimestamp(STARTED + 500),
        PullRequestWatchUntil::Checks,
        None,
        false,
    );
    assert_eq!(changes(&started, &removed("a", STARTED, "x")), told("x"));
    let old = look(&started, &removed("a", STARTED - 1_000, "x"));
    assert_eq!(old.changes, []);
    assert_eq!(changes(&old.next, &removed("b", STARTED, "y")), told("y"));
    let landed = look(&quiet, &removed("landed", STARTED, "merged"));
    assert_eq!(landed.changes, []);
    assert_eq!(
        landed.next.queue_removal,
        SeenQueueRemoval::Seen("landed".into())
    );
}

#[test]
fn a_watch_begun_again_tells_nothing_the_last_one_told() {
    let broken = WatchedPullRequest {
        mergeability: PullRequestMergeability::Conflicting,
        ..read(&[check("lint", Failure), check("test", Success)])
    };
    let ended = look(&watch(), &broken).next;
    let again =
        PullRequestWatch::starting(at(30), PullRequestWatchUntil::Merged, Some(&ended), false);
    assert_eq!(again.until, PullRequestWatchUntil::Merged);
    assert_eq!((again.started_at, again.remarks_through), (at(30), at(30)));
    assert_eq!(again.checks_pending, None);
    assert_eq!(changes(&again, &broken), []);
    // What came since is news, though this is its first read.
    let worse = WatchedPullRequest {
        checks: vec![check("lint", Failure), check("test", Failure)],
        ..broken.clone()
    };
    assert_eq!(
        changes(&again, &worse)[0],
        ChecksFailed(vec![check("test", Failure)])
    );
    assert_eq!(changes(&again, &pushed(broken)).len(), 2);
    // One ended before it read anything begins as a first one would.
    let unread =
        PullRequestWatch::starting(at(30), PullRequestWatchUntil::Checks, Some(&fresh()), false);
    assert_eq!(unread.awaiting_baseline, Some(Baseline::All));
}

#[test]
fn what_it_remembers_reads_back_as_it_was_kept() {
    let mut kept = look(
        &watch(),
        &read(&[required("test", Success), check("e2e", Pending)]),
    )
    .next;
    kept.queue_removal = SeenQueueRemoval::Seen("id".into());
    let json = serde_json::to_string(&kept).unwrap();
    assert_eq!(
        serde_json::from_str::<PullRequestWatch>(&json).unwrap(),
        kept
    );
}
