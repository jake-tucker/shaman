//! Stacked git actions as a Client asks for them and follows them, over real
//! Git and real hooks.

use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::{
    protocol::{
        GIT_STACKED_ACTIONS_PATH, GIT_WORKING_TREE_STATUS_PATH, GitActionErrorKind,
        GitActionEventKind, GitActionId, GitActionPhase, GitHookStream, PullRequestLinkSource,
        git_stacked_action_events_path,
    },
    provider::{ProviderEvent, ProviderWatchId},
};
use tokio::time::timeout;

use super::fixture::{
    Served, Setup, UserClone, open_on, opened, opens, output, reads_open, spelled,
};
use crate::support::{PROGRESS_DEADLINE, fake_github::FakeResponse};

fn hook_started(event: &GitActionEventKind) -> bool {
    matches!(event, GitActionEventKind::HookStarted { .. })
}

fn hook_wrote(event: &GitActionEventKind) -> bool {
    matches!(event, GitActionEventKind::HookOutput { .. })
}

#[tokio::test]
async fn a_commit_holds_everything_changed_and_tells_its_hooks_as_they_run() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.commit("gone.txt", "add a file");
    clone.write("README.md", "widget, improved\n");
    clone.write("new dir/naïve.txt", "new\n");
    std::fs::remove_file(clone.main.join("gone.txt")).unwrap();
    clone.hooks.steps(
        "pre-commit",
        &["out checking style", "err all clear", "touch ran"],
    );

    let ran = served
        .run(json!({
            "directory": clone.main, "action": "commit",
            "commit_message": "Improve the widget\n\nIt was plain.\n",
        }))
        .await;

    assert_eq!(ran.phases(), [GitActionPhase::Commit]);
    let kinds = ran
        .events
        .iter()
        .map(|event| event.event.clone())
        .collect::<Vec<_>>();
    assert!(matches!(
        &kinds[0],
        GitActionEventKind::ActionStarted { phases, .. } if *phases == [GitActionPhase::Commit]
    ));
    let said = |text: &str| GitActionEventKind::HookOutput {
        stream: GitHookStream::Stderr,
        text: text.to_owned(),
    };
    assert_eq!(
        kinds[2..6],
        [
            GitActionEventKind::HookStarted {
                hook: "pre-commit".into()
            },
            said("checking style"),
            said("all clear"),
            GitActionEventKind::HookFinished {
                hook: "pre-commit".into(),
                exit_code: 0
            },
        ],
        "Git hands on what a commit's hooks write on either output as one"
    );
    assert!(
        ran.events
            .windows(2)
            .all(|pair| pair[0].seq + 1 == pair[1].seq)
    );
    let commit = ran.finished().commit.expect("it committed");
    assert_eq!(commit.sha, clone.head());
    assert_eq!(commit.subject, "Improve the widget");
    assert_eq!(commit.copy, None);
    assert_eq!(
        clone.git(&clone.main, &["log", "-1", "--format=%B"]),
        "Improve the widget\n\nIt was plain."
    );
    assert_eq!(clone.status(), "");
    let stands = std::fs::read_to_string(clone.main.join("README.md")).unwrap();
    assert_eq!(clone.tree()["README.md"], stands.trim_end());
    assert_eq!(clone.hooks.runs("pre-commit").len(), 1);
}

#[tokio::test]
async fn a_commit_of_files_named_leaves_whatever_else_is_staged_as_it_was() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.commit("staged.txt", "staged before");
    clone.commit("[a].txt", "a name a pattern would match");
    clone.commit("gone.txt", "to be removed");
    for (file, contents) in [
        ("staged.txt", "staged now\n"),
        ("[a].txt", "asked for\n"),
        ("a.txt", "not asked for\n"),
        ("README.md", "not asked for\n"),
    ] {
        clone.write(file, contents);
    }
    clone.git(&clone.main, &["add", "--", "staged.txt"]);
    std::fs::remove_file(clone.main.join("gone.txt")).unwrap();

    let outcome = served
        .run(json!({
            "directory": clone.main, "action": "commit",
            "file_paths": ["[a].txt", "gone.txt"], "commit_message": "Only these",
        }))
        .await
        .finished();

    assert_eq!(outcome.commit.unwrap().sha, clone.head());
    assert_eq!(clone.committed(), ["[a].txt", "gone.txt"]);
    assert_eq!(
        clone.tree(),
        UserClone::holding(&[
            ("README.md", "widget"),
            ("[a].txt", "asked for"),
            ("staged.txt", "staged before"),
        ])
    );
    assert_eq!(
        clone.status(),
        " M README.md\nM  staged.txt\n?? a.txt",
        "what was staged stays so, and what was committed is changed no more"
    );

    let before = clone.head();
    let (status, refused) = served
        .refusal(
            GIT_STACKED_ACTIONS_PATH,
            json!({ "directory": clone.main, "action": "commit", "file_paths": [] }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused.kind, GitActionErrorKind::InvalidRequest);
    let unknown = served
        .run(json!({
            "directory": clone.main, "action": "commit",
            "file_paths": ["nowhere.txt"], "commit_message": "Nothing",
        }))
        .await;
    assert_eq!(unknown.error().kind, GitActionErrorKind::InvalidRequest);
    let unchanged = served
        .run(json!({
            "directory": clone.main, "action": "commit",
            "file_paths": ["[a].txt"], "commit_message": "Nothing",
        }))
        .await;
    assert_eq!(unchanged.error().kind, GitActionErrorKind::NothingToCommit);
    assert_eq!(clone.head(), before);
    assert_eq!(clone.status(), " M README.md\nM  staged.txt\n?? a.txt");
}

#[tokio::test]
async fn a_hook_that_refuses_commits_nothing_and_the_same_commit_is_tried_again() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    clone
        .hooks
        .steps("pre-commit", &["err style is off", "exit 3"]);
    let before = clone.head();
    let request =
        json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" });

    let ran = served.run(request.clone()).await;

    assert_eq!(ran.error().kind, GitActionErrorKind::HookFailed);
    assert_eq!(
        ran.error().message,
        "the pre-commit hook refused the commit, ending with code 3"
    );
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Commit));
    assert_eq!(ran.outcome.commit, None);
    assert_eq!(ran.output(), ["style is off"]);
    assert_eq!(clone.head(), before);

    clone.hooks.steps("pre-commit", &[]);
    assert!(served.run(request).await.finished().commit.is_some());
}

/// What a hook left waiting does once it is let go: nothing, where it was
/// ended. It would be seen to within a poll of the stub's.
async fn assert_hook_is_gone(clone: &UserClone) {
    clone.hooks.touch("release");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!clone.hooks.holds("survived"), "the hook outlived its Git");
}

const WAITS: [&str; 4] = [
    "out waiting",
    "touch began",
    "wait release",
    "touch survived",
];

#[tokio::test]
async fn a_hook_still_running_once_its_time_is_up_is_ended_with_all_it_started() {
    let clone = UserClone::new();
    let served = Served::with(
        &clone,
        Setup {
            hook_timeout: Duration::from_millis(2_500),
            ..Setup::default()
        },
    )
    .await;
    clone.write("README.md", "improved\n");
    clone.hooks.steps("pre-commit", &WAITS);
    let before = clone.head();

    let ran = served
        .run(json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" }))
        .await;

    assert!(clone.hooks.holds("began"));
    assert_eq!(ran.error().kind, GitActionErrorKind::TimedOut);
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Commit));
    assert_eq!(clone.head(), before);
    assert_hook_is_gone(&clone).await;
}

#[tokio::test]
async fn cancelling_an_action_ends_its_hook_and_gives_its_worktree_up_at_once() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    clone.hooks.steps("pre-commit", &WAITS);
    let request =
        json!({ "directory": clone.main, "action": "commit_push", "commit_message": "Improve" });
    let action = served.begin(request.clone()).await;
    let mut following = served.follow(action, None).await;
    let heard = following.until(hook_wrote).await;
    assert_eq!(output(&heard), ["waiting"], "it is told as the hook runs");

    let (status, refused) = served
        .refusal(GIT_STACKED_ACTIONS_PATH, request.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused.kind, GitActionErrorKind::ActionAlreadyRunning);

    served.cancel(action).await;
    let ran = following.through().await;
    assert_eq!(ran.error().kind, GitActionErrorKind::Cancelled);
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Commit));
    assert_hook_is_gone(&clone).await;

    // One that ended has nothing left to cancel, and one never begun is none.
    served.cancel(action).await;
    let path = git_stacked_action_events_path(GitActionId::default());
    let missing = served.ask(Method::GET, &path, &Value::Null).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    clone.hooks.steps("pre-commit", &[]);
    let outcome = served.run(request).await.finished();
    assert_eq!(outcome.push.unwrap().sha, clone.head());
}

#[tokio::test]
async fn a_push_s_hook_is_cancelled_and_the_commit_before_it_stands() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.git(&clone.main, &["switch", "--quiet", "-c", "fix"]);
    clone.write("README.md", "improved\n");
    clone.hooks.steps("pre-push", &WAITS);
    let action = served
        .begin(json!({
            "directory": clone.main, "action": "commit_push", "commit_message": "Improve",
        }))
        .await;
    let mut following = served.follow(action, None).await;
    following.until(hook_wrote).await;
    served.cancel(action).await;

    let ran = following.through().await;

    assert_eq!(ran.error().kind, GitActionErrorKind::Cancelled);
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Push));
    assert_eq!(
        ran.outcome.commit.expect("the commit stands").sha,
        clone.head()
    );
    assert_eq!(clone.published("fix"), None);
    assert_hook_is_gone(&clone).await;
}

#[tokio::test]
async fn another_worktree_runs_its_own_action_beside_one_held_up_by_a_hook() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    let linked = clone.root.join("linked");
    clone.git(
        &clone.main,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "aside",
            &spelled(&linked),
        ],
    );
    clone.write("README.md", "improved\n");
    clone
        .hooks
        .steps("pre-commit", &["out waiting", "wait release"]);
    let request = |directory: &std::path::Path| json!({ "directory": directory, "action": "commit", "commit_message": "Improve" });
    let held = served.begin(request(&clone.main)).await;
    let mut following = served.follow(held, None).await;
    following.until(hook_wrote).await;

    clone.hooks.steps("pre-commit", &[]);
    std::fs::write(linked.join("README.md"), "aside\n").unwrap();
    let beside = served.run(request(&linked)).await.finished();
    assert_eq!(
        beside.commit.unwrap().sha,
        clone.git(&linked, &["rev-parse", "HEAD"])
    );

    clone.hooks.touch("release");
    assert!(following.through().await.finished().commit.is_some());
}

#[tokio::test]
async fn a_follower_coming_back_hears_what_it_missed_up_to_what_is_kept() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    let lines = (0..600)
        .map(|number| format!("out line {number}"))
        .collect::<Vec<_>>();
    clone.hooks.steps(
        "pre-commit",
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let action = served
        .begin(json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" }))
        .await;
    let last = {
        // Goes away part way through, and the action goes on without it.
        let mut following = served.follow(action, None).await;
        following.until(hook_started).await.pop().unwrap().seq
    };

    let back = served.follow(action, Some(last)).await.through().await;
    assert!(back.events[0].seq > last);
    assert!(back.outcome.commit.is_some());

    let replayed = served.follow(action, None).await.through().await;
    let kept = replayed.output();
    assert_eq!(kept.len(), 512);
    assert_eq!(kept.first().unwrap(), "line 88");
    assert_eq!(kept.last().unwrap(), "line 599");
    assert_eq!(
        replayed.phases(),
        [GitActionPhase::Commit],
        "a phase outlasts the output after it"
    );
    let end = replayed.events.last().unwrap().seq;
    let mut nothing = served.follow(action, Some(end)).await;
    assert_eq!(nothing.next().await, None);
}

#[tokio::test]
async fn what_a_hook_writes_is_told_with_no_control_sequence_or_credential_in_it() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    clone.hooks.steps(
        "pre-commit",
        &[
            "out \u{1b}[1;31merror\u{1b}[0m: \u{202e}gnorw",
            "err fetching https://me:s3cret@example.test/x.git",
            "err using ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "exit 1",
        ],
    );
    let ran = served
        .run(json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" }))
        .await;
    assert_eq!(
        ran.output(),
        [
            "error: gnorw",
            "fetching https://***@example.test/x.git",
            "using ***"
        ]
    );
}

#[tokio::test]
async fn a_push_tracks_a_branch_of_its_own_name_and_never_overwrites_one() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    // One made from a remote's branch tracks that one, which a push from it
    // is not meant for.
    clone.git(
        &clone.main,
        &["switch", "--quiet", "-c", "fix", "--track", "origin/main"],
    );
    let first = clone.commit("fix.txt", "fix it");
    let request = json!({ "directory": clone.main, "action": "push" });
    clone
        .hooks
        .steps("pre-push", &["err checking", "stdin pushed"]);

    let ran = served.run(request.clone()).await;

    assert_eq!(ran.phases(), [GitActionPhase::Push]);
    assert!(
        ran.output().contains(&"checking".to_owned()),
        "{:?}",
        ran.output()
    );
    let push = ran.finished().push.unwrap();
    assert_eq!(
        (push.remote.as_str(), push.branch.as_str(), &push.sha),
        ("origin", "fix", &first)
    );
    assert!(!push.up_to_date);
    assert!(
        clone.hooks.read("pushed").contains("refs/heads/fix"),
        "{}",
        clone.hooks.read("pushed")
    );
    assert_eq!(clone.published("fix"), Some(first.clone()));
    assert_ne!(clone.published("main"), Some(first.clone()));
    assert_eq!(
        clone.git(&clone.main, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/fix"
    );
    clone.hooks.steps("pre-push", &[]);
    assert!(
        served
            .run(request.clone())
            .await
            .finished()
            .push
            .unwrap()
            .up_to_date
    );

    // Someone else's commit there, which is not here.
    let tree = clone.git(&clone.origin, &["rev-parse", "fix^{tree}"]);
    let theirs = clone.git(
        &clone.origin,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            "fix",
            "-m",
            "theirs",
        ],
    );
    clone.git(&clone.origin, &["update-ref", "refs/heads/fix", &theirs]);
    clone.write("fix.txt", "more\n");
    let ran = served
        .run(json!({
            "directory": clone.main, "action": "commit_push", "commit_message": "More",
        }))
        .await;
    assert_eq!(
        ran.error().kind,
        GitActionErrorKind::PushRejected,
        "{:?}",
        ran.error()
    );
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Push));
    assert_eq!(ran.outcome.commit.unwrap().sha, clone.head());
    assert_eq!(clone.published("fix"), Some(theirs));

    // Once theirs is brought in, the push alone is what is left to do.
    clone.git(&clone.main, &["pull", "--quiet", "--rebase"]);
    let push = served.run(request).await.finished().push.unwrap();
    assert_eq!(clone.published("fix"), Some(push.sha));
}

#[tokio::test]
async fn a_new_branch_holds_the_commit_and_the_one_it_was_made_from_stays_put() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    let main = clone.head();
    clone.git(&clone.main, &["branch", "feature/improve-widget"]);
    clone.write("README.md", "improved\n");

    let ran = served
        .run(json!({
            "directory": clone.main, "action": "commit", "feature_branch": true,
            "commit_message": "Improve the widget",
        }))
        .await;

    assert_eq!(
        ran.phases(),
        [GitActionPhase::Branch, GitActionPhase::Commit]
    );
    let outcome = ran.finished();
    assert_eq!(
        outcome.branch.unwrap().name,
        "feature/improve-widget-2",
        "a name held already is numbered past"
    );
    assert_eq!(clone.branch(), "feature/improve-widget-2");
    assert_eq!(clone.git(&clone.main, &["rev-parse", "main"]), main);
    assert_eq!(clone.git(&clone.main, &["rev-parse", "HEAD^"]), main);
    assert_eq!(
        clone.git(
            &clone.main,
            &[
                "config",
                "branch.feature/improve-widget-2.shaman-base-branch"
            ]
        ),
        "main"
    );

    for (request, kind) in [
        (
            json!({ "directory": clone.main, "action": "commit", "feature_branch": true }),
            GitActionErrorKind::NothingToCommit,
        ),
        (
            json!({ "directory": clone.main, "action": "push", "feature_branch": true }),
            GitActionErrorKind::InvalidRequest,
        ),
        (
            json!({ "directory": clone.main, "action": "rebase" }),
            GitActionErrorKind::InvalidRequest,
        ),
        (
            json!({ "directory": clone.root, "action": "commit" }),
            GitActionErrorKind::NoWorktree,
        ),
    ] {
        let (_, refused) = served.refusal(GIT_STACKED_ACTIONS_PATH, request).await;
        assert_eq!(refused.kind, kind);
    }
    assert_eq!(clone.branch(), "feature/improve-widget-2");
}

/// An action is for the branch and the commit whoever asked was shown: of any
/// other, nothing is done and they are told what moved.
#[tokio::test]
async fn a_worktree_that_moved_since_it_was_shown_is_refused_before_anything_is_done() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    let shown = clone.head();
    clone.git(&clone.main, &["switch", "--quiet", "-c", "steady"]);
    clone.commit("README.md", "somebody else's");
    clone.write("README.md", "improved\n");
    let moved = clone.head();
    let asked = |action: &str, branch: &str, head: &str| {
        json!({
            "directory": clone.main, "action": action, "commit_message": "Improve",
            "expected_branch": branch, "expected_head": head,
        })
    };
    for action in [
        "commit",
        "push",
        "create_pr",
        "commit_push",
        "commit_push_pr",
    ] {
        for (branch, head, why) in [
            ("main", &moved, "is on steady now, not on main"),
            ("steady", &shown, "steady has moved from "),
        ] {
            let (status, refused) = served
                .refusal(GIT_STACKED_ACTIONS_PATH, asked(action, branch, head))
                .await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(refused.kind, GitActionErrorKind::WorktreeMoved);
            assert!(refused.message.contains(why), "{}", refused.message);
        }
    }
    assert_eq!(clone.head(), moved);
    assert_eq!(clone.published("steady"), None);
    let outcome = served
        .run(asked("commit_push", "steady", &moved))
        .await
        .finished();
    assert_eq!(outcome.push.unwrap().sha, clone.head());
}

/// Whoever asks says what they were shown is committed, and is refused a commit
/// that would hold less of it, with nothing made and nothing staged; what they
/// were shown and has been put back since is none of it.
#[tokio::test]
async fn a_commit_holds_what_its_reader_was_shown_or_is_not_made() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.commit("missed.txt", "missed before");
    clone.commit("put-back.txt", "as it was");
    let head = clone.head();
    // Told not to look, Git says nothing of it wherever it is asked.
    clone.git(
        &clone.main,
        &["update-index", "--assume-unchanged", "missed.txt"],
    );
    clone.write("missed.txt", "missed, and changed\n");
    clone.write("README.md", "improved\n");
    let asked = |shown: &[&str]| {
        json!({
            "directory": clone.main, "action": "commit", "commit_message": "Improve",
            "expected_files": shown,
        })
    };

    let shown = ["README.md", "missed.txt", "put-back.txt"];
    let ran = served.run(asked(&shown)).await;
    let refused = ran.error();
    assert_eq!(refused.kind, GitActionErrorKind::GitFailed, "{refused:?}");
    assert!(
        refused.message.contains("leave missed.txt out"),
        "{}",
        refused.message
    );
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Commit));
    assert_eq!(clone.head(), head);
    assert_eq!(clone.git(&clone.main, &["diff", "--cached"]), "");

    clone.write("missed.txt", "missed before");
    served.run(asked(&shown)).await.finished();
    assert_eq!(
        clone.tree(),
        UserClone::holding(&[
            ("README.md", "improved"),
            ("missed.txt", "missed before"),
            ("put-back.txt", "as it was"),
        ])
    );
}

#[tokio::test]
async fn files_left_in_conflict_are_never_committed() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.git(&clone.main, &["switch", "--quiet", "-c", "theirs"]);
    clone.commit("README.md", "theirs");
    clone.git(&clone.main, &["switch", "--quiet", "main"]);
    clone.commit("README.md", "ours");
    assert!(!clone.try_git(&clone.main, &["merge", "theirs"]).0);
    let request = json!({ "directory": clone.main, "action": "commit", "commit_message": "Merge" });

    let (_, refused) = served
        .refusal(GIT_STACKED_ACTIONS_PATH, request.clone())
        .await;
    assert_eq!(refused.kind, GitActionErrorKind::Conflicted);

    clone.write("README.md", "both\n");
    clone.git(&clone.main, &["add", "README.md"]);
    let mut named = request.clone();
    named["file_paths"] = json!(["README.md"]);
    let (_, refused) = served.refusal(GIT_STACKED_ACTIONS_PATH, named).await;
    assert_eq!(refused.kind, GitActionErrorKind::Conflicted);
    served.run(request).await.finished();
    assert_eq!(
        clone
            .git(&clone.main, &["log", "-1", "--format=%P"])
            .split(' ')
            .count(),
        2,
        "the merge is concluded"
    );
}

#[tokio::test]
async fn a_worktree_a_session_works_in_is_pushed_from_but_never_committed() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    clone.git(&clone.main, &["switch", "--quiet", "-c", "fix"]);
    clone.commit("fix.txt", "fix it");
    clone.write("README.md", "half done");
    let (session, work) = served
        .working_session(&clone.main, "Improve the widget")
        .await;
    let commit =
        json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" });

    let mut branched = commit.clone();
    branched["feature_branch"] = json!(true);
    for request in [&commit, &branched] {
        let (status, refused) = served
            .refusal(GIT_STACKED_ACTIONS_PATH, request.clone())
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(refused.kind, GitActionErrorKind::SessionsWorking);
        assert_eq!(refused.working_sessions.len(), 1);
        assert_eq!(refused.working_sessions[0].session_id, session);
        let title = &refused.working_sessions[0].title;
        assert!(refused.message.contains(title), "{}", refused.message);
    }
    assert_eq!(clone.branch(), "fix");
    assert!(
        served
            .run(json!({ "directory": clone.main, "action": "push" }))
            .await
            .finished()
            .push
            .is_some()
    );

    // A Watch its Turn leaves behind keeps no one from committing.
    work.emit(ProviderEvent::WatchStarted {
        watch_id: ProviderWatchId::new("tests"),
        description: "cargo test".to_owned(),
    });
    work.emit(ProviderEvent::TurnCompleted);
    served
        .session_where(session, |session| {
            session.session.monitoring_since.is_some()
        })
        .await;
    assert!(served.run(commit).await.finished().commit.is_some());
}

/// A Session that begins working after an action was asked for, and before it
/// commits, is seen before anything is committed under it.
#[tokio::test]
async fn a_session_that_begins_working_meanwhile_stops_the_commit() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    let before = clone.head();
    let action = served
        .begin(json!({ "directory": clone.main, "action": "commit" }))
        .await;
    let errand = timeout(PROGRESS_DEADLINE, served.codex.next_errand())
        .await
        .expect("the message is being written");
    let (session, _work) = served.working_session(&clone.main, "Change it all").await;
    errand.succeed(json!({ "subject": "Improve", "body": "" }));

    let ran = served.follow(action, None).await.through().await;
    assert_eq!(ran.error().kind, GitActionErrorKind::SessionsWorking);
    assert_eq!(ran.error().working_sessions[0].session_id, session);
    assert_eq!(clone.head(), before);
}

#[tokio::test]
async fn a_branch_is_committed_pushed_and_opened_as_a_pull_request_its_session_links() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    let session = served.idle_session(&clone.main, "Improve the widget").await;
    opens(&served.github, 12);
    clone.write("README.md", "improved\n");

    let ran = served
        .run(json!({
            "directory": clone.main, "action": "commit_push_pr", "feature_branch": true,
            "session_id": session, "commit_message": "Improve the widget",
            "pr_title": "Improve the widget", "pr_body": "It was plain.", "draft": true,
        }))
        .await;

    assert_eq!(
        ran.phases(),
        [
            GitActionPhase::Branch,
            GitActionPhase::Commit,
            GitActionPhase::Push,
            GitActionPhase::Pr,
        ]
    );
    let outcome = ran.finished();
    assert_eq!(
        clone.published("feature/improve-widget"),
        Some(clone.head())
    );
    let pr = outcome.pr.unwrap();
    assert_eq!(pr.pull_request.number, 12);
    assert_eq!(pr.url, "https://github.com/me/widget/pull/12");
    assert!(pr.linked && !pr.already_open);
    assert_eq!(pr.copy, None);
    let asked = served
        .github
        .requests_to_path("/repos/me/widget/pulls")
        .pop()
        .expect("GitHub was asked to open it");
    let body: Value = serde_json::from_slice(&asked.body).unwrap();
    assert_eq!(
        body,
        json!({
            "title": "Improve the widget", "body": "It was plain.", "base": "main",
            "head": "feature/improve-widget", "draft": true,
        })
    );
    let linked = served
        .session_where(session, |session| !session.linked_pull_requests.is_empty())
        .await
        .linked_pull_requests;
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].source, PullRequestLinkSource::Created);
    assert_eq!(linked[0].pull_request.number, 12);

    // The branch's status says so at once, without its Forge being asked.
    let status: shaman::protocol::BranchPullRequestStatus = served
        .answer(
            "/v1/git/branch-pr-status",
            json!({ "directory": clone.main }),
        )
        .await;
    assert_eq!(status.pull_request.unwrap().pull_request.number, 12);
}

/// A machine too slow for Git to answer on is told so, never that the
/// Worktree it is working in is no Repository's.
#[tokio::test]
async fn a_worktree_git_is_too_slow_to_read_is_not_said_to_be_in_no_repository() {
    let clone = UserClone::new();
    let served = Served::with(
        &clone,
        Setup {
            reads_within: Some(Duration::ZERO),
            ..Setup::default()
        },
    )
    .await;
    let (_, refused) = served
        .refusal(
            GIT_STACKED_ACTIONS_PATH,
            json!({ "directory": clone.main, "action": "push" }),
        )
        .await;
    assert_eq!(refused.kind, GitActionErrorKind::GitFailed);
    let status = served
        .ask(
            Method::POST,
            GIT_WORKING_TREE_STATUS_PATH,
            &json!({ "directory": clone.main }),
        )
        .await
        .text()
        .await
        .unwrap();
    for said in [refused.message, status] {
        assert!(said.contains("Git could not read "), "{said}");
        assert!(!said.contains("is in no Git"), "{said}");
    }
}

#[tokio::test]
async fn a_base_the_repository_has_not_is_refused_before_anything_is_committed_or_pushed() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    opens(&served.github, 4);
    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/fix"]);
    clone.write("fix.txt", "fixed\n");
    let before = clone.head();
    let request = |base: &str| {
        json!({
            "directory": clone.main, "action": "commit_push_pr", "base_branch": base,
            "commit_message": "Fix it", "pr_title": "Fix", "pr_body": "It.",
        })
    };
    let (_, refused) = served
        .refusal(GIT_STACKED_ACTIONS_PATH, request("releese"))
        .await;
    assert_eq!(refused.kind, GitActionErrorKind::InvalidRequest);
    assert_eq!(
        refused.message,
        "me/widget has no branch releese, so nothing was done: name another base branch to \
         merge into"
    );
    // One only here is no more one it may merge into.
    clone.git(&clone.main, &["branch", "local-only", "main"]);
    served
        .refusal(GIT_STACKED_ACTIONS_PATH, request("local-only"))
        .await;
    assert_eq!(clone.head(), before);
    assert_eq!(clone.published("feature/fix"), None);

    // One there is asked of the repository itself, so it need not be known here yet, and is offered once it is.
    clone.git(&clone.origin, &["branch", "release/0.9", "main"]);
    let bases = async || -> Vec<String> {
        let status: shaman::protocol::WorkingTreeStatus = served
            .answer(
                GIT_WORKING_TREE_STATUS_PATH,
                json!({ "directory": clone.main }),
            )
            .await;
        status.base_branches
    };
    assert_eq!(bases().await, ["main"]);
    let ran = served.run(request("release/0.9")).await;
    assert_eq!(
        ran.phases(),
        [
            GitActionPhase::Commit,
            GitActionPhase::Push,
            GitActionPhase::Pr
        ]
    );
    clone.git(&clone.main, &["fetch", "--quiet", "origin"]);
    assert_eq!(bases().await, ["main", "feature/fix", "release/0.9"]);

    // With nobody there to ask, what was last heard of it stands.
    std::fs::rename(&clone.origin, clone.root.join("away.git")).unwrap();
    clone.write("fix.txt", "fixed again\n");
    let (_, refused) = served
        .refusal(GIT_STACKED_ACTIONS_PATH, request("releese"))
        .await;
    assert!(
        refused.message.starts_with(
            "origin could not be asked whether me/widget has a branch releese, and none is known"
        ),
        "{}",
        refused.message
    );
    let ran = served.run(request("release/0.9")).await;
    assert_eq!(
        ran.outcome.failed_phase,
        Some(GitActionPhase::Push),
        "it is let begin"
    );
}

#[tokio::test]
async fn a_pull_request_pushes_only_what_is_not_there_and_one_already_open_is_answered() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    let open = opens(&served.github, 3);
    let request = json!({
        "directory": clone.main, "action": "create_pr", "pr_title": "Fix", "pr_body": "It.",
    });
    let (status, refused) = served
        .refusal(GIT_STACKED_ACTIONS_PATH, request.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refused.kind, GitActionErrorKind::OnBaseBranch);

    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/fix"]);
    clone.commit("fix.txt", "fix it");
    let ran = served.run(request.clone()).await;
    assert_eq!(ran.phases(), [GitActionPhase::Push, GitActionPhase::Pr]);
    assert_eq!(ran.finished().pr.unwrap().pull_request.number, 3);

    *open.lock().unwrap() = Some(open_on(3, "feature/fix"));
    let ran = served.run(request).await;
    assert_eq!(
        ran.phases(),
        [GitActionPhase::Pr],
        "there is nothing to push"
    );
    let pr = ran.finished().pr.unwrap();
    assert!(pr.already_open);
    assert_eq!(pr.title, "Open already");
    assert_eq!(
        served
            .github
            .rest_calls_to(Method::POST, "/repos/me/widget/pulls"),
        1
    );
}

#[tokio::test]
async fn a_pull_request_github_refuses_leaves_the_push_and_is_tried_again_alone() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    reads_open(&served.github);
    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/fix"]);
    clone.write("fix.txt", "fixed\n");
    served.github.on(
        Method::POST,
        "/repos/me/widget/pulls",
        FakeResponse::status(422).with_json(json!({
            "message": "Validation Failed",
            "errors": [{ "message": "No commits between main and feature/fix" }],
        })),
    );
    served.github.on(
        Method::POST,
        "/repos/me/widget/pulls",
        FakeResponse::status(201).with_json(opened(4, "feature/fix", "Fix", false)),
    );
    let ran = served
        .run(json!({
            "directory": clone.main, "action": "commit_push_pr", "commit_message": "Fix",
            "pr_title": "Fix", "pr_body": "It.",
        }))
        .await;
    assert_eq!(ran.error().kind, GitActionErrorKind::ForgeRefused);
    assert!(
        ran.error()
            .message
            .contains("Validation Failed: No commits between main and feature/fix"),
        "{}",
        ran.error().message
    );
    assert_eq!(ran.outcome.failed_phase, Some(GitActionPhase::Pr));
    assert!(ran.outcome.commit.is_some());
    assert_eq!(clone.published("feature/fix"), Some(clone.head()));

    let ran = served
        .run(json!({
            "directory": clone.main, "action": "create_pr", "pr_title": "Fix", "pr_body": "It.",
        }))
        .await;
    assert_eq!(ran.phases(), [GitActionPhase::Pr]);
    ran.finished();
}

#[tokio::test]
async fn a_server_that_stops_ends_the_hooks_its_actions_run() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    clone.hooks.steps("pre-commit", &WAITS);
    let action = served
        .begin(json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" }))
        .await;
    let mut following = served.follow(action, None).await;
    following.until(hook_wrote).await;
    drop(following);
    timeout(PROGRESS_DEADLINE, served.stop())
        .await
        .expect("the Server waits on no hook");
    assert_hook_is_gone(&clone).await;
}
