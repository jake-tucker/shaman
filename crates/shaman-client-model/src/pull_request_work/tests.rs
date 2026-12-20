//! The work on pull requests by acts and answers in, and readings, asks and
//! outcomes out, with no Server and no runtime.

use std::path::PathBuf;

use shaman_protocol::{
    BranchPullRequest, BranchPullRequestStatus, CheckoutAssociation, CheckoutId, CheckoutKind,
    CheckoutRevision, CheckoutSummary, CopyProvenance, ExecutionDirectory, ForgeErrorKind,
    ForgeKind, GeneratedCommitMessage, GeneratedPullRequestDraft, GitActionError,
    GitActionErrorKind, GitActionEvent, GitActionEventKind, GitActionId, GitActionOutcome,
    GitActionPhase, GitBranchOutcome, GitCommitOutcome, GitHookStream, GitPullRequestOutcome,
    GitPushOutcome, GitStackedAction, IssueLinkSource, IssueRef, IssueScopeEntry, IssueScopeRef,
    IssueScopes, IssueTrackerKind, PullRequestCheck, PullRequestCheckState, PullRequestCheckout,
    PullRequestCheckoutMode, PullRequestChecksState, PullRequestLinkSource,
    PullRequestMergeability, PullRequestRef, PullRequestReviewDecision, PullRequestSnapshot,
    PullRequestState, PullRequestStatus, PullRequestStatuses, PullRequestWatchSummary,
    PullRequestWatchUntil, PushTarget, RepositoryId, ResolvedPullRequest, ResolvedWorkspace,
    SessionId, SessionIssueLink, SessionPullRequestLink, SessionPullRequestLinks,
    SourceControlAvailability, StackedGitActionRequest, WatchPullRequestAnswer, WorkingTreeChange,
    WorkingTreeFile, WorkingTreeStatus, WorkspaceId,
};

use super::*;
use crate::{fixtures::root, status::StatusRole};

pub(crate) const NOW: SessionTimestamp = SessionTimestamp(10_000_000);

pub(crate) fn named(number: u64) -> PullRequestRef {
    PullRequestRef {
        forge: ForgeKind::GitHub,
        host: "github.com".to_owned(),
        repository: "acme/widgets".to_owned(),
        number,
    }
}

pub(crate) fn snapshot(title: &str) -> PullRequestSnapshot {
    PullRequestSnapshot {
        state: PullRequestState::Open,
        is_draft: false,
        title: title.to_owned(),
        head_branch: "steady-menu".to_owned(),
        base_branch: "main".to_owned(),
        author: Some("octocat".to_owned()),
        checks_state: PullRequestChecksState::Pending,
        review_decision: PullRequestReviewDecision::ReviewRequired,
        mergeability: PullRequestMergeability::Mergeable,
        additions: 3,
        deletions: 1,
        changed_files: 1,
        updated_at: SessionTimestamp(1),
        synced_at: SessionTimestamp(1),
    }
}

pub(crate) fn link(number: u64) -> SessionPullRequestLink {
    SessionPullRequestLink {
        pull_request: named(number),
        url: Some(named(number).page()),
        source: PullRequestLinkSource::Created,
        linked_at: SessionTimestamp(number),
        snapshot: Some(snapshot("Steady the menu")),
        watch: None,
    }
}

pub(crate) fn watch(until: PullRequestWatchUntil, holding: bool) -> PullRequestWatchSummary {
    PullRequestWatchSummary {
        until,
        holding,
        checks_pending: Some(holding),
        started_at: SessionTimestamp(1),
        holding_since: holding.then_some(SessionTimestamp(NOW.0 - 150_000)),
        last_checked_at: Some(SessionTimestamp(NOW.0 - 5 * 60_000)),
    }
}

pub(crate) fn issue_link() -> SessionIssueLink {
    SessionIssueLink {
        issue: issue("7"),
        display_key: "#7".to_owned(),
        title: "The menu wobbles".to_owned(),
        url: "https://github.com/acme/widgets/issues/7".to_owned(),
        source: IssueLinkSource::Manual,
        linked_at: SessionTimestamp(1),
    }
}

fn issue(key: &str) -> IssueRef {
    IssueRef {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".to_owned(),
        site: String::new(),
        scope: "acme/widgets".to_owned(),
        key: key.to_owned(),
        connection_id: None,
    }
}

fn links(pull_requests: Vec<SessionPullRequestLink>) -> SessionLinks {
    SessionLinks {
        session: SessionReference::new(Outlook::Local, SessionId::new()),
        directory: Some(root().to_path_buf()),
        workspace: WorkspaceId("widgets".to_owned()),
        pull_requests,
        issues: vec![issue_link()],
    }
}

fn work() -> PullRequestWork {
    let mut work = PullRequestWork::default();
    work.tick(NOW);
    work
}

/// The one ask `work` makes that `is` picks out, every other let go.
pub(crate) fn asked(work: &mut PullRequestWork, is: impl Fn(&WorkRequest) -> bool) -> WorkAsk {
    let mut asks = work
        .take_asks()
        .into_iter()
        .filter(|ask| is(&ask.request))
        .collect::<Vec<_>>();
    assert_eq!(asks.len(), 1, "one such ask: {asks:?}");
    asks.remove(0)
}

pub(crate) fn answer(
    work: &mut PullRequestWork,
    ask: &WorkAsk,
    response: WorkResponse,
) -> Option<Box<StartFromPullRequest>> {
    work.take_answer(
        WorkAnswer {
            id: ask.id,
            result: Ok(response),
        },
        None,
    )
}

fn fail(
    work: &mut PullRequestWork,
    ask: &WorkAsk,
    failure: WorkFailure,
) -> Option<Box<StartFromPullRequest>> {
    work.take_answer(
        WorkAnswer {
            id: ask.id,
            result: Err(failure),
        },
        None,
    )
}

fn refused(kind: GitActionErrorKind, message: &str) -> WorkFailure {
    WorkFailure {
        git: Some(Box::new(GitActionError::new(kind, message))),
        ..WorkFailure::said(message)
    }
}

// ---- What a branch most wants done ----

pub(crate) fn repository() -> RepositoryId {
    RepositoryId::from_metadata("git", root())
}

fn place() -> Workplace {
    Workplace {
        at: WorktreeAt {
            origin: Outlook::Local,
            checkout: CheckoutId::from_root(&repository(), root()),
        },
        root: root().to_path_buf(),
        session: Some(SessionId::new()),
    }
}

pub(crate) fn tree(changed: &[&str]) -> WorkingTreeStatus {
    WorkingTreeStatus {
        repository_id: repository(),
        branch: Some("steady-menu".to_owned()),
        head_sha: Some("a".repeat(40)),
        staged: Vec::new(),
        unstaged: changed
            .iter()
            .map(|path| WorkingTreeFile {
                path: (*path).to_owned(),
                change: WorkingTreeChange::Modified,
            })
            .collect(),
        untracked: Vec::new(),
        is_default_branch: false,
        has_upstream: true,
        upstream_ref: Some("origin/steady-menu".to_owned()),
        ahead_count: 0,
        behind_count: 0,
        ahead_of_default_count: 0,
        default_base_branch: Some("origin/main".to_owned()),
        shipped_by_merged_pr: false,
        pull_request: None,
        push_target: Some(to_origin(Some("steady-menu"))),
        new_branch_push_target: Some(to_origin(None)),
        base_branches: vec!["main".to_owned(), "release/0.9".to_owned()],
    }
}

/// A push of `branch` to this repository's own `origin`.
fn to_origin(branch: Option<&str>) -> PushTarget {
    PushTarget {
        remote: "origin".to_owned(),
        branch: branch.map(str::to_owned),
        repository: Some("acme/widgets".to_owned()),
        host: Some("github.com".to_owned()),
    }
}

pub(crate) fn branch_status(
    state: Option<PullRequestState>,
    checked_at: u64,
) -> BranchPullRequestStatus {
    BranchPullRequestStatus {
        repository_id: repository(),
        branch: "steady-menu".to_owned(),
        pull_request: state.map(|state| BranchPullRequest {
            pull_request: named(142),
            url: named(142).page(),
            head_sha: "a".repeat(40),
            snapshot: PullRequestSnapshot {
                state,
                ..snapshot("Steady the menu")
            },
        }),
        checked_at: SessionTimestamp(checked_at),
        problem: None,
    }
}

#[test]
fn a_branch_is_offered_what_it_most_wants_done() {
    use GitStackedAction::{CommitPush, CommitPushPr, CreatePr, Push};
    let clean = tree(&[]);
    let changed = tree(&["menu.rs"]);
    let ahead = WorkingTreeStatus {
        ahead_count: 2,
        ahead_of_default_count: 2,
        ..clean.clone()
    };
    let pushed = WorkingTreeStatus {
        ahead_of_default_count: 2,
        ..clean.clone()
    };
    let never_pushed = WorkingTreeStatus {
        has_upstream: false,
        upstream_ref: None,
        ahead_of_default_count: 3,
        ..clean.clone()
    };
    let on_default = |status: &WorkingTreeStatus| WorkingTreeStatus {
        is_default_branch: true,
        ..status.clone()
    };
    let detached = WorkingTreeStatus {
        branch: None,
        ..changed.clone()
    };
    for (status, open, wants) in [
        (&changed, false, Some(CommitPushPr)),
        (&changed, true, Some(CommitPush)),
        // A pull request from the branch it would merge into is none.
        (&on_default(&changed), false, Some(CommitPush)),
        (&ahead, false, Some(Push)),
        (&ahead, true, Some(Push)),
        (&on_default(&ahead), false, Some(Push)),
        (&never_pushed, false, Some(Push)),
        (&pushed, false, Some(CreatePr)),
        (&pushed, true, None),
        (&on_default(&pushed), false, None),
        (&clean, false, None),
        (&detached, false, None),
    ] {
        assert_eq!(smart_action(status, open), wants, "{status:?} open: {open}");
    }
    assert_eq!(unpushed(&ahead), 2);
    assert_eq!(unpushed(&never_pushed), 3);
    assert_eq!(unpushed(&pushed), 0);
}

#[test]
fn a_file_changed_twice_over_is_listed_once_as_it_stands() {
    let mut status = tree(&["menu.rs"]);
    status.staged = vec![
        WorkingTreeFile {
            path: "menu.rs".to_owned(),
            change: WorkingTreeChange::Added,
        },
        WorkingTreeFile {
            path: "bar.rs".to_owned(),
            change: WorkingTreeChange::Deleted,
        },
    ];
    status.untracked = vec!["new.rs".to_owned()];
    let files = changed_files(&status)
        .into_iter()
        .map(|file| (file.path, file.change))
        .collect::<Vec<_>>();
    assert_eq!(
        files,
        [
            ("bar.rs".to_owned(), WorkingTreeChange::Deleted),
            ("menu.rs".to_owned(), WorkingTreeChange::Modified),
            ("new.rs".to_owned(), WorkingTreeChange::Added),
        ]
    );
}

pub(crate) fn is_tree(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::WorkingTree { .. })
}

/// Stands `work` in `place`, its Worktree as `status` says.
fn stand(work: &mut PullRequestWork, place: &Workplace, status: WorkingTreeStatus) {
    work.stand_in(Some(place.clone()));
    let ask = asked(work, is_tree);
    answer(work, &ask, WorkResponse::WorkingTree(Box::new(status)));
}

#[test]
fn a_worktree_read_while_it_moved_is_read_again_and_one_read_at_a_time() {
    let mut work = work();
    let place = place();
    work.stand_in(Some(place.clone()));
    work.stand_in(Some(place.clone()));
    let first = asked(&mut work, is_tree);
    assert!(work.tree(&place.at).is_none());
    work.read_tree(&place.at, place.root.clone());
    work.read_tree(&place.at, place.root.clone());
    assert!(work.take_asks().is_empty(), "one read at a time");
    answer(
        &mut work,
        &first,
        WorkResponse::WorkingTree(Box::new(tree(&[]))),
    );
    let second = asked(&mut work, is_tree);
    answer(
        &mut work,
        &second,
        WorkResponse::WorkingTree(Box::new(tree(&["menu.rs"]))),
    );
    assert!(work.take_asks().is_empty());
    assert_eq!(
        work.smart_action(&place.at),
        Some(GitStackedAction::CommitPushPr)
    );
    // An answer come again is to nothing.
    answer(
        &mut work,
        &first,
        WorkResponse::WorkingTree(Box::new(tree(&[]))),
    );
    assert_eq!(
        work.smart_action(&place.at),
        Some(GitStackedAction::CommitPushPr)
    );
}

#[test]
fn a_branchs_pull_request_is_the_one_last_read_whichever_is_heard_last() {
    let mut work = work();
    let place = place();
    stand(&mut work, &place, tree(&["menu.rs"]));
    work.take_branch_status(
        &Outlook::Local,
        branch_status(Some(PullRequestState::Open), 20),
    );
    assert_eq!(
        work.smart_action(&place.at),
        Some(GitStackedAction::CommitPush)
    );
    work.take_branch_status(&Outlook::Local, branch_status(None, 10));
    assert!(work.branch_pull_request(&place.at).is_some());
    // Another Server's branch of the same name is another branch.
    work.take_branch_status(
        &Outlook::Remote("studio".to_owned()),
        branch_status(None, 30),
    );
    assert!(work.branch_pull_request(&place.at).is_some());
    work.take_branch_status(
        &Outlook::Local,
        branch_status(Some(PullRequestState::Merged), 40),
    );
    assert_eq!(
        work.smart_action(&place.at),
        Some(GitStackedAction::CommitPushPr)
    );
}

// ---- Links and watches ----

fn is_links(request: &WorkRequest) -> bool {
    matches!(
        request,
        WorkRequest::Watch { .. }
            | WorkRequest::Unwatch { .. }
            | WorkRequest::LinkPullRequest { .. }
            | WorkRequest::UnlinkPullRequest { .. }
            | WorkRequest::LinkIssue { .. }
            | WorkRequest::UnlinkIssue { .. }
    )
}

#[test]
fn a_session_is_told_by_the_pull_request_holding_it_then_an_open_one() {
    let mut merged = link(3);
    merged.snapshot.as_mut().expect("read").state = PullRequestState::Merged;
    let open = link(1);
    let mut held = link(2);
    assert_eq!(
        primary_pull_request(&[open.clone(), merged.clone()])
            .expect("one")
            .pull_request
            .number,
        1
    );
    held.watch = Some(watch(PullRequestWatchUntil::Checks, true));
    assert_eq!(
        primary_pull_request(&[open, held, link(9), merged])
            .expect("one")
            .pull_request
            .number,
        2
    );
}

#[test]
fn a_base_is_suggested_by_what_is_written_of_it_and_one_written_whole_is_left_alone() {
    let mut work = work();
    let place = place();
    let mut status = tree(&["menu.rs"]);
    status.base_branches = [
        "main",
        "steady-menu",
        "maintenance",
        "Release/0.9",
        "sly\u{202e}",
    ]
    .map(str::to_owned)
    .to_vec();
    work.open_actions(place, Some(GitStackedAction::CommitPushPr), &[]);
    let ask = asked(&mut work, is_tree);
    answer(&mut work, &ask, WorkResponse::WorkingTree(Box::new(status)));
    let suggested = |work: &PullRequestWork| work.actions_reading().unwrap().base_suggestions;
    assert_eq!(
        suggested(&work),
        ["main", "maintenance", "Release/0.9"],
        "neither the branch itself nor one that is not drawn as it is named"
    );
    work.edit_field(WorkField::BaseBranch);
    work.set_text("rel".to_owned());
    assert_eq!(suggested(&work), ["Release/0.9"]);
    assert!(work.take_base(None));
    assert_eq!(
        work.text_field(),
        Some((WorkField::BaseBranch, "Release/0.9"))
    );
    work.set_text("main".to_owned());
    assert!(!work.take_base(None), "it is one, whatever else holds it");
    assert!(work.take_base(Some("maintenance".to_owned())));
    work.choose_action(GitStackedAction::Commit);
    assert!(suggested(&work).is_empty(), "nothing is merged");
}

#[test]
fn how_a_pull_request_is_watched_is_said_no_more_exactly_than_it_is_known() {
    let mut work = work();
    let mut held = link(142);
    held.watch = Some(watch(PullRequestWatchUntil::Checks, true));
    let mut quiet = link(9);
    quiet.watch = Some(watch(PullRequestWatchUntil::Merged, false));
    let links = links(vec![held, quiet, link(5)]);
    work.open_links(&links);
    let cards = work.pull_request_cards(&links);
    let said = cards
        .iter()
        .map(|card| card.watch.words.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            "Watching · holding 2m",
            "Watching · quiet · checked within the last 5m",
            "Not watched",
        ]
    );
    let standing = cards
        .iter()
        .map(|card| card.watch.standing.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        standing,
        [
            "Holding · 2m",
            "Quiet · checked within the last 5m",
            "Not watched",
        ]
    );
    assert!(cards[0].focused, "the one the session is told by");
    // It is drawn again only as a minute comes round, not before.
    let next = work.changes_at(Some(&links)).expect("an age moves");
    assert_eq!(next, SessionTimestamp(NOW.0 + 30_000));
    work.tick(next);
    assert_eq!(
        work.pull_request_cards(&links)[0].watch.words,
        "Watching · holding 3m"
    );
}

#[test]
fn a_watch_is_begun_changed_and_stopped_one_change_at_a_time() {
    let mut work = work();
    let mut links = links(vec![link(142)]);
    work.open_links(&links);
    work.take_asks();
    work.act_on_link(&links, LinkAct::Watch);
    let ask = asked(&mut work, is_links);
    let WorkRequest::Watch { request, .. } = &ask.request else {
        panic!("a watch is asked for: {ask:?}");
    };
    assert_eq!(request.until, Some(PullRequestWatchUntil::Checks));
    assert!(work.pull_request_cards(&links)[0].changing);

    work.act_on_link(&links, LinkAct::Unlink);
    assert!(work.take_asks().is_empty(), "a second change is refused");
    assert!(
        work.notice()
            .expect("and said so")
            .text
            .contains("isn't finished yet")
    );
    answer(&mut work, &ask, WorkResponse::Watched(Box::default()));
    links.pull_requests[0].watch = Some(watch(PullRequestWatchUntil::Checks, true));

    work.act_on_link(&links, LinkAct::Until);
    let ask = asked(&mut work, is_links);
    assert!(matches!(&ask.request, WorkRequest::Watch { request, .. }
        if request.until == Some(PullRequestWatchUntil::Merged)));
    answer(&mut work, &ask, WorkResponse::Watched(Box::default()));
    work.act_on_link(&links, LinkAct::Watch);
    let ask = asked(&mut work, is_links);
    assert!(matches!(ask.request, WorkRequest::Unwatch { .. }));
    fail(&mut work, &ask, WorkFailure::said("the disk is full"));
    let notice = work.notice().expect("why it could not");
    assert_eq!(notice.text, "The disk is full");
    assert_eq!(notice.role, StatusRole::Error);
    assert!(!work.pull_request_cards(&links)[0].changing);
}

#[test]
fn watching_one_that_has_ended_says_there_is_nothing_left_to_watch() {
    let mut work = work();
    let links = links(vec![link(142)]);
    // Asked by a command, with no list open: it is said outside one.
    work.watch(&links, &named(142), None);
    let ask = asked(&mut work, is_links);
    answer(
        &mut work,
        &ask,
        WorkResponse::Watched(Box::new(WatchPullRequestAnswer {
            linked_pull_requests: Vec::new(),
            already_ended_state: Some(PullRequestState::Merged),
        })),
    );
    assert_eq!(
        work.take_said()[0].text,
        "#142 is merged already, so there's nothing left to watch"
    );
}

#[test]
fn the_list_stays_on_what_it_stood_on_as_links_come_and_go() {
    let mut work = work();
    let mut links = links(vec![link(1), link(2), link(3)]);
    work.open_links(&links);
    work.move_link_focus(&links, -1);
    let focused = |work: &PullRequestWork, links: &SessionLinks| {
        work.pull_request_cards(links)
            .iter()
            .find(|card| card.focused)
            .map(|card| card.pull_request.number)
    };
    assert_eq!(focused(&work, &links), Some(2));
    links.pull_requests.remove(0);
    assert_eq!(focused(&work, &links), Some(2));
    links
        .pull_requests
        .retain(|link| link.pull_request.number != 2);
    assert_eq!(focused(&work, &links), Some(3), "one gone gives way");
    work.move_link_focus(&links, 9);
    assert!(work.issue_cards(&links)[0].focused);
    assert_eq!(
        work.act_on_link(&links, LinkAct::Open),
        WorkOutcome::OpenIssue(IssueAt::new(Outlook::Local, &issue("7")))
    );
    work.act_on_link(&links, LinkAct::Unlink);
    assert!(matches!(
        asked(&mut work, is_links).request,
        WorkRequest::UnlinkIssue { .. }
    ));
}

#[test]
fn only_a_web_page_is_opened_whatever_a_links_address_says() {
    let mut work = work();
    let mut sly = link(142);
    sly.url = Some("javascript:alert(1)".to_owned());
    let links = links(vec![sly]);
    work.open_links(&links);
    assert_eq!(
        work.act_on_link(&links, LinkAct::Open),
        WorkOutcome::OpenLink("https://github.com/acme/widgets/pull/142".to_owned())
    );
}

#[test]
fn what_others_wrote_is_shown_with_nothing_in_it_that_acts() {
    let mut work = work();
    let mut sly = link(142);
    let snapshot = sly.snapshot.as_mut().expect("read");
    snapshot.title = "Steady\u{1b}]8;;https://evil.test\u{7} the\u{202e} menu\n".to_owned();
    snapshot.head_branch = "steady\u{200b}\u{1b}[31m".to_owned();
    let links = links(vec![sly]);
    work.open_links(&links);
    let card = &work.pull_request_cards(&links)[0];
    assert_eq!(card.title, "Steady]8;;https://evil.test the menu");
    assert_eq!(
        card.branches,
        Some(("steady[31m".to_owned(), "main".to_owned()))
    );
}

#[test]
fn what_an_answer_comes_to_is_said_where_its_own_session_is_looked_at() {
    let mut work = work();
    let one = links(vec![link(142)]);
    work.open_links(&one);
    work.take_asks();
    work.act_on_link(&one, LinkAct::Watch);
    let watching = asked(&mut work, is_links);
    // Its reader is looking at another's links as it is answered.
    let other = links(vec![link(9)]);
    work.open_links(&other);
    answer(&mut work, &watching, WorkResponse::Watched(Box::default()));
    assert_eq!(work.notice(), None);
    assert_eq!(
        work.take_said(),
        [SaidElsewhere {
            of: Some(one.session.clone()),
            text: "Watching #142 until its checks finish".to_owned(),
        }]
    );
    // And at its git actions, as another fails.
    work.act_on_link(&other, LinkAct::Unlink);
    let unlinking = asked(&mut work, is_links);
    work.open_actions(place(), Some(GitStackedAction::Push), &[]);
    fail(&mut work, &unlinking, WorkFailure::said("not just now"));
    assert_eq!(work.notice(), None);
    assert_eq!(work.take_said()[0].of, Some(other.session));
}

fn is_checks(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::Checks { .. })
}

fn checks(checks: Option<Vec<PullRequestCheck>>) -> WorkResponse {
    WorkResponse::Checks(PullRequestStatuses {
        statuses: vec![PullRequestStatus {
            pull_request: named(142),
            url: None,
            snapshot: Some(snapshot("Steady the menu")),
            checks,
            problem: None,
        }],
    })
}

#[test]
fn checks_are_listed_by_name_where_asked_for_and_read_again_as_they_move() {
    let mut work = work();
    let mut links = links(vec![link(142)]);
    work.open_links(&links);
    work.take_asks();
    work.act_on_link(&links, LinkAct::Checks);
    let expanded = |work: &PullRequestWork, links: &SessionLinks| {
        work.pull_request_cards(links)[0].expanded.clone()
    };
    assert_eq!(expanded(&work, &links), Some(ChecksReading::Reading));
    let ask = asked(&mut work, is_checks);
    answer(
        &mut work,
        &ask,
        checks(Some(vec![PullRequestCheck {
            name: "build\u{202e}\n".to_owned(),
            state: PullRequestCheckState::Pending,
            url: None,
            required: true,
        }])),
    );
    let Some(ChecksReading::Checks(rows)) = expanded(&work, &links) else {
        panic!("the checks are listed");
    };
    assert_eq!((rows[0].name.as_str(), rows[0].word), ("build", "running"));
    work.follow_checks(&links);
    assert!(work.take_asks().is_empty(), "nothing moved");
    // One still runs, so they are read again once their Server would: the
    // last may finish with all of them standing together as they did.
    let due = SessionTimestamp(NOW.0 + 15_000);
    assert_eq!(work.changes_at(Some(&links)), Some(due));
    work.tick(SessionTimestamp(due.0 - 1));
    work.follow_checks(&links);
    assert!(work.take_asks().is_empty(), "its server would say the same");
    work.tick(due);
    work.follow_checks(&links);
    work.follow_checks(&links);
    let again = asked(&mut work, is_checks);
    assert_eq!(work.changes_at(Some(&links)), None, "it is being read");
    answer(
        &mut work,
        &again,
        checks(Some(vec![PullRequestCheck {
            name: "build".to_owned(),
            state: PullRequestCheckState::Success,
            url: None,
            required: true,
        }])),
    );
    assert_eq!(work.changes_at(Some(&links)), None, "none runs any more");
    links.pull_requests[0]
        .snapshot
        .as_mut()
        .expect("read")
        .checks_state = PullRequestChecksState::Success;
    work.follow_checks(&links);
    work.follow_checks(&links);
    asked(&mut work, is_checks);
    work.act_on_link(&links, LinkAct::Checks);
    assert_eq!(expanded(&work, &links), None);
}

#[test]
fn checks_waiting_on_somebodys_approval_are_read_again_seldom() {
    let mut work = work();
    let links = links(vec![link(142)]);
    work.open_links(&links);
    work.take_asks();
    work.act_on_link(&links, LinkAct::Checks);
    let check = |state| PullRequestCheck {
        name: "deploy".to_owned(),
        state,
        url: None,
        required: false,
    };
    use PullRequestCheckState::{ActionRequired, Pending, Success};
    for (states, after) in [
        (vec![ActionRequired, Success], 60_000),
        (vec![ActionRequired, Pending], 15_000),
    ] {
        let ask = asked(&mut work, is_checks);
        let listed = states.into_iter().map(check).collect();
        answer(&mut work, &ask, checks(Some(listed)));
        let due = SessionTimestamp(work.now().0 + after);
        assert_eq!(work.changes_at(Some(&links)), Some(due));
        work.tick(due);
        work.follow_checks(&links);
    }
}

#[test]
fn checks_a_server_does_not_list_are_said_to_be_so() {
    let mut work = work();
    let mut links = links(vec![link(142)]);
    links.session.origin = Outlook::Remote("studio".to_owned());
    work.open_links(&links);
    work.take_asks();
    work.act_on_link(&links, LinkAct::Checks);
    let ask = asked(&mut work, is_checks);
    answer(&mut work, &ask, checks(None));
    assert_eq!(
        work.pull_request_cards(&links)[0].expanded,
        Some(ChecksReading::Unknown(
            "Its checks aren't listed there — update Shaman on studio".to_owned()
        ))
    );
}

fn form(work: &PullRequestWork) -> Option<LinkForm> {
    match work.sheet() {
        Some(WorkSheet::Links(sheet)) => sheet.form.clone(),
        _ => None,
    }
}

fn resolved(number: u64) -> ResolvedPullRequest {
    ResolvedPullRequest {
        pull_request: named(number),
        url: named(number).page(),
        snapshot: snapshot("Steady the menu"),
        head_sha: "b".repeat(40),
        head_repository: Some("acme/widgets".to_owned()),
        is_cross_repository: false,
        maintainer_can_modify: false,
        base_remote: Some("origin".to_owned()),
        body: String::new(),
    }
}

fn is_resolve(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::ResolvePullRequest(_))
}

fn answer_with(
    work: &mut PullRequestWork,
    links: &SessionLinks,
    ask: &WorkAsk,
    response: WorkResponse,
) {
    work.take_answer(
        WorkAnswer {
            id: ask.id,
            result: Ok(response),
        },
        Some(links),
    );
}

#[test]
fn a_reference_is_found_then_linked_and_what_was_found_before_it_changed_is_not() {
    let mut work = work();
    let links = links(vec![link(142)]);
    work.open_links(&links);
    work.take_asks();
    work.open_link_form();
    work.set_text("#15".to_owned());
    work.submit_link(&links);
    let superseded = asked(&mut work, is_resolve);
    work.set_text("#159".to_owned());
    answer_with(
        &mut work,
        &links,
        &superseded,
        WorkResponse::PullRequest(Box::new(resolved(15))),
    );
    assert!(work.take_asks().is_empty(), "#15 is not what is written");
    work.submit_link(&links);
    work.submit_link(&links);
    let ask = asked(&mut work, is_resolve);
    answer_with(
        &mut work,
        &links,
        &ask,
        WorkResponse::PullRequest(Box::new(resolved(159))),
    );
    let linking = asked(&mut work, is_links);
    assert!(
        matches!(&linking.request, WorkRequest::LinkPullRequest { request, .. }
        if request.pull_request == named(159)
            && request.source == PullRequestLinkSource::Manual)
    );
    // Asked of the Server, it can be changed no longer.
    work.set_text("#1".to_owned());
    assert_eq!(form(&work).expect("still open").reference, "#159");
    fail(
        &mut work,
        &linking,
        WorkFailure {
            forge: Some(ForgeErrorKind::NotFound),
            ..WorkFailure::said("nothing there")
        },
    );
    let failed = form(&work).expect("what was written is kept");
    assert_eq!(failed.reference, "#159");
    assert!(
        failed
            .problem
            .expect("why")
            .message
            .contains("GitHub has nothing there")
    );
    work.submit_link(&links);
    let ask = asked(&mut work, is_resolve);
    answer_with(
        &mut work,
        &links,
        &ask,
        WorkResponse::PullRequest(Box::new(resolved(159))),
    );
    let linking = asked(&mut work, is_links);
    answer_with(
        &mut work,
        &links,
        &linking,
        WorkResponse::PullRequestLinks(SessionPullRequestLinks::default()),
    );
    assert_eq!(form(&work), None, "linked, the field closes");
}

#[test]
fn an_address_says_itself_which_it_is_and_one_linked_already_is_not_linked_again() {
    let mut work = work();
    let links = links(vec![link(142)]);
    work.open_links(&links);
    work.take_asks();
    work.open_link_form();
    work.set_text("https://github.com/acme/widgets/issues/9".to_owned());
    assert_eq!(form(&work).expect("open").kind, LinkKind::Issue);
    work.set_text("https://github.com/Acme/Widgets/pull/142".to_owned());
    assert_eq!(form(&work).expect("open").kind, LinkKind::PullRequest);
    work.submit_link(&links);
    assert!(work.take_asks().is_empty());
    assert_eq!(
        form(&work).expect("open").problem.expect("why").message,
        "#142 is linked already"
    );
}

#[test]
fn an_issue_is_found_by_its_number_in_the_workspaces_own_repository() {
    let mut work = work();
    let links = links(Vec::new());
    let scope = |name: &str, workspace: &str, primary| IssueScopeEntry {
        scope: IssueScopeRef {
            tracker: IssueTrackerKind::GitHub,
            host: "github.com".to_owned(),
            site: String::new(),
            scope: name.to_owned(),
            connection_id: None,
        },
        workspace_id: WorkspaceId(workspace.to_owned()),
        primary,
        remote: None,
        issues_enabled: None,
        writable: true,
    };
    let scopes = IssueScopes {
        scopes: vec![
            scope("acme/other", "other", true),
            scope("me/widgets", "widgets", false),
            scope("acme/widgets", "widgets", true),
        ],
        url_patterns: Vec::new(),
    };
    for (written, found) in [
        ("#12", Ok(("acme/widgets", "12"))),
        ("ACME/other#3", Ok(("acme/other", "3"))),
        (
            "acme/none#3",
            Err("Acme/none isn't a repository of any workspace here — give the issue's URL"),
        ),
    ] {
        work.open_links(&links);
        work.open_link_form();
        work.switch_link_kind();
        work.set_text(written.to_owned());
        work.take_asks();
        work.submit_link(&links);
        let ask = asked(&mut work, |request| *request == WorkRequest::IssueScopes);
        answer_with(
            &mut work,
            &links,
            &ask,
            WorkResponse::IssueScopes(scopes.clone()),
        );
        match found {
            Ok((scope, key)) => {
                let ask = asked(&mut work, is_links);
                let WorkRequest::LinkIssue { request, .. } = &ask.request else {
                    panic!("an issue is linked: {ask:?}");
                };
                assert_eq!(
                    (
                        request.link.issue.scope.as_str(),
                        request.link.issue.key.as_str()
                    ),
                    (scope, key)
                );
                answer(
                    &mut work,
                    &ask,
                    WorkResponse::IssueLinks(shaman_protocol::SessionIssueLinks {
                        session_id: links.session.session_id,
                        links: Vec::new(),
                    }),
                );
            }
            Err(why) => assert_eq!(
                form(&work).expect("open").problem.expect("why").message,
                why
            ),
        }
    }
    work.open_link_form();
    work.switch_link_kind();
    work.set_text("the menu".to_owned());
    work.submit_link(&links);
    assert!(form(&work).expect("open").problem.is_some());
}

// ---- Stacked git actions ----

fn is_message(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::WriteCommitMessage(_))
}

fn is_draft(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::WritePullRequest(_))
}

fn is_begin(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::BeginAction(_))
}

fn begun_with(ask: &WorkAsk) -> &StackedGitActionRequest {
    match &ask.request {
        WorkRequest::BeginAction(request) => request,
        other => panic!("an action is begun: {other:?}"),
    }
}

fn written_by(errand: bool) -> CopyProvenance {
    CopyProvenance {
        generated_by_errand: errand,
        fallback_reason: (!errand).then(|| "the provider took too long".to_owned()),
    }
}

fn message(subject: &str, errand: bool) -> WorkResponse {
    WorkResponse::CommitMessage(Box::new(GeneratedCommitMessage {
        subject: subject.to_owned(),
        body: "It wobbled.".to_owned(),
        branch: None,
        provenance: written_by(errand),
    }))
}

fn drafted(title: &str) -> WorkResponse {
    WorkResponse::PullRequestDraft(Box::new(GeneratedPullRequestDraft {
        title: title.to_owned(),
        body: "## Summary\n- steady".to_owned(),
        base_branch: "main".to_owned(),
        template: Some(".github/PULL_REQUEST_TEMPLATE.md".to_owned()),
        provenance: written_by(true),
    }))
}

/// The actions open over a Worktree with `changed`, on `preset`, what was
/// asked to be written for them answering the tests' ask.
fn open(preset: Option<GitStackedAction>, changed: &[&str]) -> (PullRequestWork, Workplace) {
    let mut work = work();
    let place = place();
    stand(&mut work, &place, tree(changed));
    work.take_asks();
    work.open_actions(place.clone(), preset, &[]);
    let ask = {
        let mut asks = work.take_asks();
        let at = asks
            .iter()
            .position(|ask| is_tree(&ask.request))
            .expect("what is changed is read as they open");
        asks.remove(at)
    };
    answer(
        &mut work,
        &ask,
        WorkResponse::WorkingTree(Box::new(tree(changed))),
    );
    (work, place)
}

fn event(seq: u64, event: GitActionEventKind) -> WorkResponse {
    WorkResponse::ActionEvent(Box::new(GitActionEvent {
        seq,
        at: NOW,
        event,
    }))
}

fn outcome() -> GitActionOutcome {
    GitActionOutcome {
        branch: None,
        commit: None,
        push: None,
        pr: None,
        failed_phase: None,
        error: None,
    }
}

fn committed() -> GitCommitOutcome {
    GitCommitOutcome {
        sha: "c0ffee1234".to_owned(),
        subject: "fix: steady the menu".to_owned(),
        copy: None,
        index_problem: None,
    }
}

fn pushed() -> GitPushOutcome {
    GitPushOutcome {
        remote: "origin".to_owned(),
        branch: "steady-menu".to_owned(),
        sha: "c0ffee1234".to_owned(),
        up_to_date: false,
    }
}

/// Draws what is to be done, and leaves its reader long enough to read it.
pub(crate) fn look(work: &mut PullRequestWork) {
    let now = work.now();
    if let Some(plan) = work.action_plan() {
        work.note_plan_shown(plan, now);
    }
    work.tick(SessionTimestamp(now.0 + CONFIRMS_AFTER_MS));
}

/// Answers how the Worktree stands, as it is being read, dropping whatever
/// else is asked.
fn reads(work: &mut PullRequestWork, status: WorkingTreeStatus) {
    let ask = asked(work, is_tree);
    answer(work, &ask, WorkResponse::WorkingTree(Box::new(status)));
}

/// Begins the action set out, its Server saying it has, and answers the ask
/// following it.
fn begin(work: &mut PullRequestWork) -> (WorkAsk, WorkAsk) {
    look(work);
    work.begin_action();
    let begun = asked(work, is_begin);
    let action_id = GitActionId::default();
    answer(work, &begun, WorkResponse::ActionBegun(action_id));
    let follow = asked(work, |request| {
        *request == WorkRequest::FollowAction { action_id }
    });
    (begun, follow)
}

#[test]
fn the_actions_open_on_what_is_wanted_with_the_words_they_need_written() {
    let (mut work, _) = open(None, &["menu.rs"]);
    let reading = work.actions_reading().expect("open");
    assert_eq!(reading.action, GitStackedAction::CommitPushPr);
    assert_eq!(
        reading.phases,
        [
            GitActionPhase::Commit,
            GitActionPhase::Push,
            GitActionPhase::Pr
        ]
    );
    let asks = work.take_asks();
    let commit = asks
        .iter()
        .find(|ask| is_message(&ask.request))
        .expect("a message is asked for");
    let draft = asks
        .iter()
        .find(|ask| is_draft(&ask.request))
        .expect("and a draft");
    answer(&mut work, commit, message("fix: steady the menu", false));
    answer(&mut work, draft, drafted("Steady the menu"));
    let reading = work.actions_reading().expect("open");
    let (message, standing) = reading.message.expect("it commits");
    assert_eq!(message.text, "fix: steady the menu\n\nIt wobbled.");
    assert_eq!(
        standing.note.as_deref(),
        Some("This says only what Git does of the change: the provider took too long")
    );
    let (title, _, standing) = reading.pull_request.expect("it opens a pull request");
    assert_eq!(title.text, "Steady the menu");
    assert_eq!(standing.note, None);
    assert_eq!(reading.base, "default (main)");
    assert_eq!(
        reading.template.as_deref(),
        Some(".github/PULL_REQUEST_TEMPLATE.md")
    );
}

#[test]
fn what_a_reader_writes_is_never_written_over_and_outlives_a_failure_and_a_closing() {
    let (mut work, place) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    let late = asked(&mut work, is_message);
    work.edit_field(WorkField::CommitMessage);
    work.set_text("fix: mine".to_owned());
    answer(&mut work, &late, message("fix: not mine", true));
    let written = |work: &PullRequestWork| {
        work.actions_reading()
            .expect("open")
            .message
            .expect("it commits")
            .0
            .text
            .to_owned()
    };
    assert_eq!(written(&work), "fix: mine");
    // Asked for again, the reader's stays theirs, which they are told.
    work.write_copy_again();
    assert!(work.take_asks().is_empty());
    assert_eq!(written(&work), "fix: mine");
    assert_eq!(
        work.notice().expect("said").text,
        "Kept the message you wrote — clear it to have it regenerated"
    );
    // Cleared, it is nobody's, and what is written stands through a failure.
    work.edit_field(WorkField::CommitMessage);
    work.set_text(" ".to_owned());
    work.finish_editing();
    work.write_copy_again();
    let again = asked(&mut work, is_message);
    answer(&mut work, &again, message("fix: theirs", true));
    work.write_copy_again();
    let again = asked(&mut work, is_message);
    fail(
        &mut work,
        &again,
        refused(GitActionErrorKind::GitFailed, "git would not say"),
    );
    assert_eq!(written(&work), "fix: theirs\n\nIt wobbled.");
    assert_eq!(
        work.actions_reading()
            .expect("open")
            .message
            .expect("it commits")
            .1
            .note
            .as_deref(),
        Some("Git would not say")
    );
    work.close();
    work.open_actions(place, Some(GitStackedAction::Commit), &[]);
    assert_eq!(written(&work), "fix: theirs\n\nIt wobbled.");
}

#[test]
fn turning_to_another_action_writes_only_what_it_wants_and_holds_the_choice() {
    let (mut work, place) = open(Some(GitStackedAction::Push), &["menu.rs"]);
    assert!(
        !work
            .take_asks()
            .iter()
            .any(|ask| is_message(&ask.request) || is_draft(&ask.request)),
        "pushing needs no words"
    );
    work.next_action(true);
    assert_eq!(
        work.actions_reading().expect("open").action,
        GitStackedAction::CreatePr
    );
    asked(&mut work, is_draft);
    work.choose_action(GitStackedAction::Commit);
    asked(&mut work, is_message);
    // What is read later never turns the actions under their reader's hands.
    work.read_tree(&place.at, place.root.clone());
    let ask = asked(&mut work, is_tree);
    answer(
        &mut work,
        &ask,
        WorkResponse::WorkingTree(Box::new(tree(&[]))),
    );
    let reading = work.actions_reading().expect("open");
    assert_eq!(reading.action, GitStackedAction::Commit);
    assert_eq!(
        reading.refusal.as_deref(),
        Some("Nothing is changed to commit")
    );
}

#[test]
fn the_files_changed_are_listed_once_and_shared_by_everything_that_reads_them() {
    let (mut work, place) = open(Some(GitStackedAction::Commit), &["bar.rs", "menu.rs"]);
    work.take_asks();
    let held = work.files(&place.at);
    let read = |work: &PullRequestWork| work.actions_reading().unwrap().files.unwrap();
    let shared = |files: &std::sync::Arc<[ChangedFile]>| std::sync::Arc::ptr_eq(&held, files);
    work.edit_field(WorkField::CommitMessage);
    for words in ["s", "st"] {
        work.set_text(words.to_owned());
        assert!(shared(&read(&work).changed));
        assert!(shared(
            &work.action_plan().expect("it may be begun").files()
        ));
    }
    work.finish_editing();
    work.toggle_files();
    work.toggle_file(Some("bar.rs"));
    assert!(shared(&read(&work).changed), "whatever is chosen of them");
    let left = work.action_plan().expect("it may be begun").files();
    assert_eq!(
        left.iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["menu.rs"]
    );
    // Read again, they are listed again.
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, tree(&["menu.rs", "new.rs"]));
    assert_eq!(read(&work).total, 2);
    assert!(!shared(&read(&work).changed));
}

#[test]
fn what_is_sent_is_what_is_set_out() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPushPr), &["bar.rs", "menu.rs"]);
    work.take_asks();
    work.toggle_feature_branch();
    work.toggle_draft();
    work.toggle_files();
    work.move_file_focus(1);
    work.toggle_file(None);
    let reading = work.actions_reading().expect("open");
    let chosen = reading
        .files
        .expect("it commits")
        .chosen
        .expect("files are chosen");
    assert_eq!(chosen.count, 1);
    let rows = chosen.rows().collect::<Vec<_>>();
    assert!(rows[1].focused && !rows[1].selected);
    work.edit_field(WorkField::CommitMessage);
    work.set_text("fix: steady\tthe menu\r\n\nIt wobbled.\u{1b}[31m".to_owned());
    work.next_field(true);
    work.set_text("Steady the menu".to_owned());
    work.finish_editing();
    work.edit_field(WorkField::BaseBranch);
    work.set_text(" next ".to_owned());
    look(&mut work);
    work.begin_action();
    let ask = asked(&mut work, is_begin);
    assert_eq!(
        *begun_with(&ask),
        StackedGitActionRequest {
            directory: PathBuf::from(root()),
            action: GitStackedAction::CommitPushPr,
            session_id: place.session,
            feature_branch: true,
            file_paths: Some(vec!["bar.rs".to_owned()]),
            draft: true,
            base_branch: Some("next".to_owned()),
            commit_message: Some("fix: steady\tthe menu\n\nIt wobbled.[31m".to_owned()),
            pr_title: Some("Steady the menu".to_owned()),
            // Left blank, it is written as the action runs.
            pr_body: None,
            // Its Server is to refuse it of any other.
            expected_branch: Some("steady-menu".to_owned()),
            expected_head: Some("a".repeat(40)),
            // Those it names are what was shown.
            expected_files: None,
        }
    );
    work.begin_action();
    assert!(work.take_asks().is_empty(), "one runs there already");
}

/// Committing everything, it says what its reader was shown of that, as much
/// as a request has room for, so that its Server leaves none of it out unsaid.
#[test]
fn a_commit_of_everything_says_which_files_were_shown_as_many_as_there_is_room_for() {
    let begun = |files: &[&str]| {
        let (mut work, place) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
        work.take_asks();
        work.read_tree(&place.at, place.root.clone());
        let ask = asked(&mut work, is_tree);
        answer(
            &mut work,
            &ask,
            WorkResponse::WorkingTree(Box::new(tree(files))),
        );
        look(&mut work);
        work.begin_action();
        let begun = begun_with(&asked(&mut work, is_begin)).clone();
        assert_eq!(begun.file_paths, None);
        begun.expected_files.expect("it says what was shown")
    };
    assert_eq!(begun(&["bar.rs", "menu.rs"]), ["bar.rs", "menu.rs"]);

    let many = (0..2_000)
        .map(|at| format!("src/generated/{at:04}.rs"))
        .collect::<Vec<_>>();
    let many = many.iter().map(String::as_str).collect::<Vec<_>>();
    let said = begun(&many);
    // As the request spells them: in quotes, with a comma between.
    let bytes = said.iter().map(|file| file.len() + 3).sum::<usize>();
    assert!(
        bytes <= shaman_protocol::EXPECTED_FILES_BYTES && bytes > 15_000,
        "{bytes}"
    );
    assert_eq!(said, many[..said.len()]);
}

#[test]
fn a_file_changed_after_files_were_chosen_is_not_among_them() {
    let (mut work, place) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    work.take_asks();
    work.toggle_files();
    work.read_tree(&place.at, place.root.clone());
    let ask = asked(&mut work, is_tree);
    answer(
        &mut work,
        &ask,
        WorkResponse::WorkingTree(Box::new(tree(&["menu.rs", "secret.env"]))),
    );
    look(&mut work);
    work.begin_action();
    assert_eq!(
        begun_with(&asked(&mut work, is_begin)).file_paths,
        Some(vec!["menu.rs".to_owned()])
    );
}

#[test]
fn a_worktree_being_worked_in_is_pushed_from_and_not_committed() {
    let (mut work, _) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
    work.take_asks();
    work.set_busy(vec!["Draw the\u{202e} menu".to_owned()]);
    let refusal = work
        .actions_reading()
        .expect("open")
        .refusal
        .expect("it is refused");
    assert_eq!(
        refusal,
        "“Draw the menu” is working in this worktree — wait for it to finish, or choose Push or \
         Create PR"
    );
    work.activate_actions();
    assert!(!work.take_asks().iter().any(|ask| is_begin(&ask.request)));
    assert_eq!(work.notice().expect("said").text, refusal);
    work.choose_action(GitStackedAction::Push);
    assert_eq!(work.actions_reading().expect("open").refusal, None);
    look(&mut work);
    work.activate_actions();
    asked(&mut work, is_begin);
}

#[test]
fn a_pull_request_onto_its_own_branch_wants_a_new_one() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPushPr), &["menu.rs"]);
    work.read_tree(&place.at, place.root.clone());
    let ask = asked(&mut work, is_tree);
    let mut on_main = tree(&["menu.rs"]);
    on_main.branch = Some("main".to_owned());
    on_main.is_default_branch = true;
    answer(
        &mut work,
        &ask,
        WorkResponse::WorkingTree(Box::new(on_main)),
    );
    assert!(
        work.actions_reading()
            .expect("open")
            .refusal
            .expect("refused")
            .contains("would merge into main itself")
    );
    work.toggle_feature_branch();
    let reading = work.actions_reading().expect("open");
    assert_eq!(reading.refusal, None);
    assert_eq!(reading.phases[0], GitActionPhase::Branch);
}

#[test]
fn an_action_is_followed_phase_by_phase_each_event_once() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPushPr), &["menu.rs"]);
    work.take_asks();
    let (_, follow) = begin(&mut work);
    let phases = |work: &PullRequestWork| {
        work.run(&place.at)
            .expect("it runs")
            .phases()
            .iter()
            .map(|step| (step.phase, step.standing))
            .collect::<Vec<_>>()
    };
    use GitActionPhase::{Commit, Pr, Push};
    use PhaseStanding::{Done, Running, Waiting};
    for (seq, heard) in [
        (
            1,
            GitActionEventKind::ActionStarted {
                action: GitStackedAction::CommitPushPr,
                phases: vec![Commit, Push, Pr],
            },
        ),
        (2, GitActionEventKind::PhaseStarted { phase: Commit }),
        (
            3,
            GitActionEventKind::HookStarted {
                hook: "pre-commit".to_owned(),
            },
        ),
        (
            4,
            GitActionEventKind::HookOutput {
                stream: GitHookStream::Stdout,
                text: "lint\u{1b}[31m ok".to_owned(),
            },
        ),
        // Replayed on a stream taken up again.
        (
            4,
            GitActionEventKind::HookOutput {
                stream: GitHookStream::Stdout,
                text: "lint ok".to_owned(),
            },
        ),
        (
            5,
            GitActionEventKind::HookFinished {
                hook: "pre-commit".to_owned(),
                exit_code: 0,
            },
        ),
        (6, GitActionEventKind::PhaseStarted { phase: Push }),
    ] {
        answer(&mut work, &follow, event(seq, heard));
    }
    assert_eq!(
        phases(&work),
        [(Commit, Done), (Push, Running), (Pr, Waiting)]
    );
    let run = work.run(&place.at).expect("it runs");
    assert_eq!(run.phase(), Some(Push));
    let output = run
        .output()
        .lines()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        output,
        [
            "Commit",
            "Running the pre-commit hook",
            "lint ok",
            "The pre-commit hook passed",
            "Push",
        ]
    );
    work.take_asks();
    answer(
        &mut work,
        &follow,
        event(
            7,
            GitActionEventKind::ActionFinished {
                outcome: Box::new(GitActionOutcome {
                    commit: Some(GitCommitOutcome {
                        index_problem: Some(
                            "the commit was made, but run `git reset` in /work".to_owned(),
                        ),
                        ..committed()
                    }),
                    push: Some(pushed()),
                    pr: Some(GitPullRequestOutcome {
                        pull_request: named(142),
                        url: named(142).page(),
                        title: "Steady the menu".to_owned(),
                        base_branch: "main".to_owned(),
                        is_draft: false,
                        already_open: false,
                        linked: true,
                        copy: None,
                    }),
                    ..outcome()
                }),
            },
        ),
    );
    let run = work.run(&place.at).expect("it ended");
    assert_eq!(*run.standing(), RunStanding::Finished);
    let lines = run.outcome_lines();
    assert!(lines.contains(&(
        "The commit was made, but run `git reset` in /work".to_owned(),
        StatusRole::Warning
    )));
    assert!(lines.contains(&(
        "Opened #142: Steady the menu".to_owned(),
        StatusRole::Success
    )));
    asked(&mut work, is_tree);
    assert_eq!(
        work.open_created(),
        WorkOutcome::OpenLink(named(142).page())
    );
    // It has said all it had to: Enter is done with it.
    work.activate_actions();
    assert!(!work.is_open());
}

#[test]
fn a_hooks_line_is_kept_as_a_terminal_would_be_left_showing_it() {
    let (mut work, place) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    let (_, follow) = begin(&mut work);
    for (seq, (written, left)) in (1..).zip([
        ("\u{1b}[1;31merror\u{1b}[0m: no menu", "error: no menu"),
        ("10%\r50%\r100%\r", "100%"),
        (
            "\u{1b}]8;;https://evil.test\u{7}here\u{1b}]8;;\u{7}",
            "here",
        ),
        ("\u{1b}]0;title\u{1b}\\after", "after"),
        ("\u{1b}(Bplain \u{202e}text", "plain text"),
        // One that never ends hides nothing after it.
        ("\u{1b}]0;never ends", "]0;never ends"),
        ("\u{1b}", ""),
    ]) {
        answer(
            &mut work,
            &follow,
            event(
                seq,
                GitActionEventKind::HookOutput {
                    stream: GitHookStream::Stdout,
                    text: written.to_owned(),
                },
            ),
        );
        let run = work.run(&place.at).expect("it runs");
        let last = run.output().lines().next_back().expect("a line");
        assert_eq!(last.text, left, "{written:?}");
    }
}

#[test]
fn no_more_than_the_last_of_what_hooks_write_is_kept() {
    let (mut work, place) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    work.take_asks();
    let (_, follow) = begin(&mut work);
    for seq in 1..=600_u64 {
        answer(
            &mut work,
            &follow,
            event(
                seq,
                GitActionEventKind::HookOutput {
                    stream: GitHookStream::Stderr,
                    text: format!("line {seq}"),
                },
            ),
        );
    }
    let output = work.run(&place.at).expect("it runs").output();
    assert_eq!(output.len(), OUTPUT_LINES);
    assert_eq!(output.let_go(), 600 - OUTPUT_LINES);
    assert_eq!(output.lines().next_back().expect("a line").text, "line 600");
    for seq in 601..=604_u64 {
        answer(
            &mut work,
            &follow,
            event(
                seq,
                GitActionEventKind::HookOutput {
                    stream: GitHookStream::Stdout,
                    text: "x".repeat(100 * 1024),
                },
            ),
        );
    }
    let output = work.run(&place.at).expect("it runs").output();
    let bytes: usize = output.lines().map(|line| line.text.len()).sum();
    assert!(bytes <= OUTPUT_BYTES, "{bytes}");
    // What a replay had let go of is said to be missing.
    answer(
        &mut work,
        &follow,
        event(
            700,
            GitActionEventKind::HookOutput {
                stream: GitHookStream::Stdout,
                text: "later".to_owned(),
            },
        ),
    );
    let output = work.run(&place.at).expect("it runs").output();
    let last = output.lines().rev().take(2).collect::<Vec<_>>();
    assert_eq!(last[0].text, "later");
    assert!(last[1].text.contains("let go of"));
}

#[test]
fn one_that_stopped_part_way_is_tried_again_from_there_and_nothing_undone() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPushPr), &["menu.rs"]);
    work.take_asks();
    work.toggle_feature_branch();
    work.edit_field(WorkField::PullRequestTitle);
    work.set_text("Steady the menu".to_owned());
    let (_, follow) = begin(&mut work);
    answer(
        &mut work,
        &follow,
        event(
            1,
            GitActionEventKind::ActionFailed {
                outcome: Box::new(GitActionOutcome {
                    branch: Some(GitBranchOutcome {
                        name: "feature/steady".to_owned(),
                    }),
                    commit: Some(committed()),
                    failed_phase: Some(GitActionPhase::Push),
                    error: Some(GitActionError::new(
                        GitActionErrorKind::HookFailed,
                        "the pre-push hook refused",
                    )),
                    ..outcome()
                }),
            },
        ),
    );
    let run = work.run(&place.at).expect("it stopped");
    assert_eq!(run.retries_from(), Some(GitActionPhase::Push));
    assert_eq!(run.phases()[2].standing, PhaseStanding::Failed);
    // Enter tries it again, its words as they now stand.
    work.edit_field(WorkField::PullRequestTitle);
    work.set_text("Steady the whole menu".to_owned());
    work.finish_editing();
    reads(&mut work, tree(&[]));
    look(&mut work);
    work.activate_actions();
    let retried = asked(&mut work, is_begin);
    let request = begun_with(&retried);
    assert_eq!(request.action, GitStackedAction::CreatePr);
    assert!(!request.feature_branch);
    assert_eq!(request.commit_message, None);
    assert_eq!(request.pr_title.as_deref(), Some("Steady the whole menu"));
    let action_id = GitActionId::default();
    answer(&mut work, &retried, WorkResponse::ActionBegun(action_id));
    let follow = asked(&mut work, |request| {
        matches!(request, WorkRequest::FollowAction { .. })
    });
    // The earlier action's stream has nothing more to say of this one, whose
    // events are numbered afresh.
    answer(
        &mut work,
        &follow,
        event(
            1,
            GitActionEventKind::PhaseStarted {
                phase: GitActionPhase::Push,
            },
        ),
    );
    let standings = |work: &PullRequestWork| {
        work.run(&place.at)
            .expect("it runs")
            .phases()
            .iter()
            .map(|step| step.standing)
            .collect::<Vec<_>>()
    };
    use PhaseStanding::{Done, Running, Waiting};
    assert_eq!(standings(&work), [Done, Done, Running, Waiting]);
    answer(
        &mut work,
        &follow,
        event(
            2,
            GitActionEventKind::ActionFinished {
                outcome: Box::new(GitActionOutcome {
                    push: Some(pushed()),
                    ..outcome()
                }),
            },
        ),
    );
    let lines = work
        .run(&place.at)
        .expect("it ended")
        .outcome_lines()
        .into_iter()
        .map(|(line, _)| line)
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [
            "Made the branch feature/steady",
            "Committed c0ffee1 fix: steady the menu",
            "Pushed to steady-menu on origin",
        ]
    );
}

#[test]
fn a_commit_refused_keeps_its_message_to_be_put_right_or_set_out_again() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
    work.take_asks();
    work.edit_field(WorkField::CommitMessage);
    work.set_text("steady".to_owned());
    let (_, follow) = begin(&mut work);
    answer(
        &mut work,
        &follow,
        event(
            1,
            GitActionEventKind::ActionFailed {
                outcome: Box::new(GitActionOutcome {
                    failed_phase: Some(GitActionPhase::Commit),
                    error: Some(GitActionError::new(
                        GitActionErrorKind::HookFailed,
                        "the commit-msg hook refused",
                    )),
                    ..outcome()
                }),
            },
        ),
    );
    reads(&mut work, tree(&["menu.rs"]));
    work.edit_field(WorkField::CommitMessage);
    assert_eq!(
        work.text_field(),
        Some((WorkField::CommitMessage, "steady"))
    );
    work.set_text("fix: steady".to_owned());
    work.finish_editing();
    look(&mut work);
    work.retry_action();
    let again = asked(&mut work, is_begin);
    assert_eq!(
        begun_with(&again).commit_message.as_deref(),
        Some("fix: steady")
    );
    assert_eq!(begun_with(&again).action, GitStackedAction::CommitPush);
    fail(
        &mut work,
        &again,
        refused(
            GitActionErrorKind::ActionAlreadyRunning,
            "another git action is running in this worktree",
        ),
    );
    let run = work.run(&place.at).expect("refused");
    assert!(matches!(run.standing(), RunStanding::Failed(error)
        if error.kind == GitActionErrorKind::ActionAlreadyRunning));
    work.set_out_again();
    assert!(work.run(&place.at).is_none());
    let (message, _) = work
        .actions_reading()
        .expect("open")
        .message
        .expect("it commits");
    assert_eq!(message.text, "fix: steady");
}

#[test]
fn stepping_back_stops_an_action_and_stepping_back_again_leaves_it_to_stop() {
    let (mut work, place) = open(Some(GitStackedAction::Push), &[]);
    work.take_asks();
    look(&mut work);
    work.begin_action();
    let begun = asked(&mut work, is_begin);
    // Before its Server has said which it is, it is stopped as soon as it has.
    work.step_back();
    assert!(work.is_open() && work.take_asks().is_empty());
    let action_id = GitActionId::default();
    answer(&mut work, &begun, WorkResponse::ActionBegun(action_id));
    let asks = work.take_asks();
    assert!(
        asks.iter()
            .any(|ask| ask.request == WorkRequest::CancelAction { action_id })
    );
    let follow = asks
        .into_iter()
        .find(|ask| ask.request == WorkRequest::FollowAction { action_id })
        .expect("it is followed");
    work.step_back();
    assert!(!work.is_open());
    answer(
        &mut work,
        &follow,
        event(
            1,
            GitActionEventKind::ActionFailed {
                outcome: Box::new(GitActionOutcome {
                    failed_phase: Some(GitActionPhase::Push),
                    error: Some(GitActionError::new(
                        GitActionErrorKind::Cancelled,
                        "the action was cancelled",
                    )),
                    ..outcome()
                }),
            },
        ),
    );
    assert!(!work.is_open(), "nothing comes back over the reader");
    assert_eq!(work.take_said()[0].text, "Push was cancelled");
    assert_eq!(
        work.run(&place.at)
            .expect("kept to be tried again")
            .phases()[0]
            .standing,
        PhaseStanding::Cancelled
    );
}

#[test]
fn an_action_nobody_can_say_the_end_of_is_said_to_be_lost() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
    work.take_asks();
    let (_, _) = begin(&mut work);
    work.close();
    work.note_run_ended();
    let RunStanding::Lost(why) = work.run(&place.at).expect("kept").standing() else {
        panic!("it is lost");
    };
    assert!(why.contains("isn't known"), "{why}");
    assert!(work.take_said()[0].text.contains("isn't known"));
    assert!(work.take_asks().is_empty(), "nobody carries out an ask now");
    // Where the reader stands is read afresh once there is a run to.
    work.stand_in(Some(place));
    asked(&mut work, is_tree);
}

// ---- What a press confirms ----

/// Whether an action was begun since this was last asked.
fn has_begun(work: &mut PullRequestWork) -> bool {
    work.take_asks().iter().any(|ask| is_begin(&ask.request))
}

fn said(work: &PullRequestWork) -> &str {
    &work.notice().expect("the reader is told why").text
}

/// A branch with something for every action to do.
fn ahead(changed: &[&str]) -> WorkingTreeStatus {
    WorkingTreeStatus {
        ahead_count: 1,
        ahead_of_default_count: 1,
        ..tree(changed)
    }
}

#[test]
fn no_action_is_begun_until_what_it_does_was_shown_and_stood() {
    for action in ACTIONS {
        let mut work = work();
        let place = place();
        stand(&mut work, &place, ahead(&["menu.rs"]));
        work.take_asks();
        work.open_actions(place.clone(), Some(action), &[]);
        // The key that opened it is pressed again before anything is read,
        // though something was read of the Worktree before.
        work.activate_actions();
        assert_eq!(work.action_plan(), None, "{action:?}");
        assert_eq!(said(&work), "Still reading what's changed here");
        let read = asked(&mut work, is_tree);
        answer(
            &mut work,
            &read,
            WorkResponse::WorkingTree(Box::new(ahead(&["menu.rs"]))),
        );
        work.take_asks();
        // Read, and not drawn yet.
        work.activate_actions();
        assert!(!has_begun(&mut work), "{action:?}");
        assert_eq!(
            said(&work),
            "Look over what this does first, then press again"
        );
        let plan = work.action_plan().expect("it may be begun");
        assert_eq!(plan.action(), action);
        work.note_plan_shown(plan.clone(), work.now());
        // Held down, it never confirms, however long that goes on.
        for _ in 0..20 {
            work.tick(SessionTimestamp(work.now().0 + CONFIRMS_AFTER_MS / 4));
            work.activate_actions();
            assert!(!has_begun(&mut work), "{action:?}");
            assert_eq!(
                said(&work),
                format!(
                    "That was too quick to have been read — wait a moment, then press again to {}",
                    action_verb(action)
                )
            );
        }
        work.tick(SessionTimestamp(work.now().0 + CONFIRMS_AFTER_MS));
        work.activate_actions();
        let begun = asked(&mut work, is_begin);
        assert_eq!(*begun_with(&begun), plan.request(), "{action:?}");
    }
}

#[test]
fn a_worktree_that_moves_after_it_was_shown_is_asked_about_again() {
    for action in ACTIONS {
        let mut committed_since = ahead(&["menu.rs"]);
        committed_since.head_sha = Some("b".repeat(40));
        let mut switched = ahead(&["menu.rs"]);
        switched.branch = Some("another".to_owned());
        let mut moves = vec![committed_since, switched];
        // What is changed matters only to an action that commits it.
        if action.commits() {
            moves.push(ahead(&["bar.rs", "menu.rs"]));
            moves.push(ahead(&["bar.rs"]));
        }
        for (moved, drawn) in moves
            .into_iter()
            .flat_map(|moved| [(moved.clone(), true), (moved, false)])
        {
            let (mut work, place) = open(Some(action), &[]);
            work.read_tree(&place.at, place.root.clone());
            reads(&mut work, ahead(&["menu.rs"]));
            look(&mut work);
            work.read_tree(&place.at, place.root.clone());
            reads(&mut work, moved);
            if drawn {
                // Drawn or not, its reader may have pressed over the last.
                look(&mut work);
            }
            work.activate_actions();
            assert!(!has_begun(&mut work), "{action:?} drawn: {drawn}");
            assert!(
                said(&work).starts_with("What's here has changed since it was shown"),
                "{}",
                said(&work)
            );
            look(&mut work);
            work.activate_actions();
            asked(&mut work, is_begin);
        }
    }
    // A file changed under a push is no news to it.
    let (mut work, place) = open(Some(GitStackedAction::Push), &[]);
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, ahead(&[]));
    look(&mut work);
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, ahead(&["menu.rs"]));
    look(&mut work);
    work.activate_actions();
    asked(&mut work, is_begin);
}

#[test]
fn words_written_as_a_key_is_pressed_are_shown_before_they_are_sent() {
    let (mut work, _) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    let writing = asked(&mut work, is_message);
    look(&mut work);
    answer(&mut work, &writing, message("fix: steady the menu", true));
    work.activate_actions();
    assert!(!has_begun(&mut work));
    look(&mut work);
    work.activate_actions();
    assert_eq!(
        begun_with(&asked(&mut work, is_begin))
            .commit_message
            .as_deref(),
        Some("fix: steady the menu\n\nIt wobbled.")
    );
}

#[test]
fn what_is_wanted_is_settled_by_what_is_read_as_the_actions_open() {
    // Read before, it wanted a commit; by now there is only a push to make.
    let mut work = work();
    let place = place();
    stand(&mut work, &place, tree(&["menu.rs"]));
    work.take_asks();
    work.open_actions(place.clone(), None, &[]);
    reads(&mut work, ahead(&[]));
    assert_eq!(
        work.actions_reading().expect("open").action,
        GitStackedAction::Push
    );
    // Nothing turns it after that.
    look(&mut work);
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, ahead(&["menu.rs"]));
    assert_eq!(
        work.actions_reading().expect("open").action,
        GitStackedAction::Push
    );
}

#[test]
fn a_worktree_that_could_not_be_read_is_read_again_and_nothing_begun() {
    let (mut work, place) = open(Some(GitStackedAction::Push), &[]);
    look(&mut work);
    work.close();
    work.open_actions(place.clone(), Some(GitStackedAction::Push), &[]);
    let ask = asked(&mut work, is_tree);
    fail(&mut work, &ask, WorkFailure::said("git would not say"));
    look(&mut work);
    work.activate_actions();
    assert_eq!(said(&work), "Reading what's changed here again");
    reads(&mut work, ahead(&[]));
    look(&mut work);
    // Nor by how it last stood, once it can be read no more.
    work.read_tree(&place.at, place.root.clone());
    let ask = asked(&mut work, is_tree);
    fail(&mut work, &ask, WorkFailure::said("git would not say"));
    work.activate_actions();
    assert_eq!(said(&work), "Reading what's changed here again");
    reads(&mut work, ahead(&[]));
    look(&mut work);
    work.activate_actions();
    asked(&mut work, is_begin);
}

#[test]
fn a_plan_says_each_thing_it_does_and_where() {
    let steps = |action, set_out: fn(&mut PullRequestWork)| {
        let (mut work, place) = open(Some(action), &[]);
        work.read_tree(&place.at, place.root.clone());
        reads(&mut work, ahead(&["bar.rs", "menu.rs"]));
        set_out(&mut work);
        work.action_plan().expect("it may be begun").steps()
    };
    use GitStackedAction::{Commit, CommitPush, CommitPushPr, CreatePr, Push};
    assert_eq!(
        steps(Commit, |_| {}),
        ["Commits 2 files to steady-menu, with a message written as it runs"]
    );
    assert_eq!(
        steps(Push, |_| {}),
        ["Pushes steady-menu to origin (acme/widgets)"]
    );
    assert_eq!(
        steps(CommitPush, |work| {
            work.toggle_feature_branch();
            work.edit_field(WorkField::CommitMessage);
            work.set_text("fix: steady\u{202e} it\n\nIt wobbled.".to_owned());
        }),
        [
            "Commits 2 files to a new branch, named as it runs: “fix: steady it”",
            "Pushes it to origin (acme/widgets)",
        ]
    );
    assert_eq!(
        steps(CommitPushPr, |work| {
            work.toggle_draft();
            work.toggle_files();
            work.toggle_file(Some("bar.rs"));
            work.edit_field(WorkField::PullRequestTitle);
            work.set_text("Steady the menu".to_owned());
        }),
        [
            "Commits 1 file to steady-menu, with a message written as it runs",
            "Pushes it to origin (acme/widgets)",
            "Opens a draft pull request into the default base: “Steady the menu”",
        ]
    );
    assert_eq!(
        steps(CreatePr, |work| {
            work.edit_field(WorkField::BaseBranch);
            work.set_text("next".to_owned());
        }),
        [
            "Pushes steady-menu to origin (acme/widgets), where it isn't there already",
            "Opens a pull request into next, titled as it runs",
        ]
    );
    // A fork's branch goes by its own name there; and a Server from before
    // this was said says nothing of it.
    let (mut work, place) = open(Some(Push), &[]);
    let mut fork = ahead(&[]);
    fork.push_target = Some(PushTarget {
        remote: "maya".to_owned(),
        branch: Some("menu".to_owned()),
        repository: Some("maya/widgets".to_owned()),
        host: Some("ghe.example".to_owned()),
    });
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, fork);
    assert_eq!(
        work.action_plan().expect("it may be begun").steps(),
        ["Pushes steady-menu to menu on maya (ghe.example/maya/widgets)"]
    );
    look(&mut work);
    let mut unsaid = ahead(&[]);
    unsaid.push_target = None;
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, unsaid);
    assert_eq!(
        work.action_plan().expect("it may be begun").steps(),
        ["Pushes steady-menu, and its server doesn't say where"]
    );
    // Going elsewhere than it was shown to, it is asked about again.
    look(&mut work);
    work.activate_actions();
    assert!(said(&work).starts_with("What's here has changed"));
}

#[test]
fn whatever_of_a_plan_changes_is_read_before_it_is_confirmed() {
    type Change = fn(&mut PullRequestWork);
    let changes: [(&str, Change); 6] = [
        ("its words", |work| {
            let ask = asked(work, is_message);
            answer(work, &ask, message("fix: theirs", true));
        }),
        ("its action", |work| {
            work.choose_action(GitStackedAction::CommitPushPr);
        }),
        ("its branch", PullRequestWork::toggle_feature_branch),
        ("its files", |work| {
            work.toggle_files();
        }),
        ("its draft", |work| {
            work.choose_action(GitStackedAction::CommitPushPr);
            work.toggle_draft();
        }),
        ("its base", |work| {
            work.choose_action(GitStackedAction::CommitPushPr);
            work.edit_field(WorkField::BaseBranch);
            work.set_text("next".to_owned());
            work.finish_editing();
        }),
    ];
    for (what, change) in changes {
        let (mut work, _) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
        look(&mut work);
        change(&mut work);
        // It is drawn, and a press comes right after.
        let plan = work.action_plan().expect("it may be begun");
        work.note_plan_shown(plan, work.now());
        work.activate_actions();
        assert!(!has_begun(&mut work), "{what}");
        assert!(said(&work).starts_with("That was too quick"), "{what}");
        // Drawn again unchanged, it is read no less for that.
        look(&mut work);
        work.activate_actions();
        asked(&mut work, is_begin);
    }
}

#[test]
fn a_clock_put_back_keeps_no_plan_waiting() {
    let (mut work, _) = open(Some(GitStackedAction::Push), &[]);
    work.read_tree(&place().at, place().root);
    reads(&mut work, ahead(&[]));
    look(&mut work);
    work.activate_actions();
    asked(&mut work, is_begin);

    let (mut work, _) = open(Some(GitStackedAction::Push), &[]);
    look(&mut work);
    let plan = work.action_plan().expect("it may be begun");
    work.note_plan_shown(plan, work.now());
    let back = NOW.0 - 3_600_000;
    work.tick(SessionTimestamp(back));
    work.activate_actions();
    assert!(!has_begun(&mut work));
    work.tick(SessionTimestamp(back + CONFIRMS_AFTER_MS));
    work.activate_actions();
    asked(&mut work, is_begin);
}

// ---- Trying again ----

/// Has the action begun stop as `phase` fails, what came before it done as
/// `outcome` says.
fn stops_at(
    work: &mut PullRequestWork,
    follow: &WorkAsk,
    phase: GitActionPhase,
    outcome: GitActionOutcome,
) {
    answer(
        work,
        follow,
        event(
            90,
            GitActionEventKind::ActionFailed {
                outcome: Box::new(GitActionOutcome {
                    failed_phase: Some(phase),
                    error: Some(GitActionError::new(
                        GitActionErrorKind::HookFailed,
                        "a hook refused",
                    )),
                    ..outcome
                }),
            },
        ),
    );
}

#[test]
fn a_hook_that_refused_is_said_to_have_once_in_what_was_written() {
    for heard_to_end in [true, false] {
        let (mut work, place) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
        work.take_asks();
        let (_, follow) = begin(&mut work);
        if heard_to_end {
            answer(
                &mut work,
                &follow,
                event(
                    89,
                    GitActionEventKind::HookFinished {
                        hook: "pre-commit".to_owned(),
                        exit_code: 1,
                    },
                ),
            );
        }
        stops_at(&mut work, &follow, GitActionPhase::Commit, outcome());
        let run = work.run(&place.at).expect("it stopped");
        let failed = run
            .output()
            .lines()
            .filter(|line| line.kind == OutputKind::Failed)
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>();
        let said = if heard_to_end {
            "The pre-commit hook failed with code 1"
        } else {
            "a hook refused"
        };
        assert_eq!(failed, [said]);
    }
}

#[test]
fn trying_again_confirms_only_what_was_shown_once_it_stopped() {
    for action in ACTIONS {
        let (mut work, place) = open(Some(action), &[]);
        work.read_tree(&place.at, place.root.clone());
        reads(&mut work, ahead(&["menu.rs"]));
        let (_, follow) = begin(&mut work);
        let first = if action.commits() {
            GitActionPhase::Commit
        } else {
            GitActionPhase::Push
        };
        stops_at(&mut work, &follow, first, outcome());
        // Pressed as it stopped, to go on or to look: nothing is tried again.
        work.activate_actions();
        assert_eq!(said(&work), "Still reading what's changed here");
        reads(&mut work, ahead(&["menu.rs"]));
        work.retry_action();
        assert!(!has_begun(&mut work), "{action:?}");
        look(&mut work);
        // An Agent changed something meanwhile.
        work.read_tree(&place.at, place.root.clone());
        let mut moved = ahead(&["bar.rs", "menu.rs"]);
        moved.head_sha = Some("b".repeat(40));
        reads(&mut work, moved);
        look(&mut work);
        work.retry_action();
        assert!(!has_begun(&mut work), "{action:?}");
        assert!(said(&work).starts_with("What's here has changed"));
        look(&mut work);
        work.retry_action();
        assert_eq!(begun_with(&asked(&mut work, is_begin)).action, action);
    }
}

/// The phases of an action heard to have begun, each in turn.
fn hears(work: &mut PullRequestWork, follow: &WorkAsk, phases: &[GitActionPhase]) {
    for (seq, phase) in (1..).zip(phases) {
        answer(
            work,
            follow,
            event(seq, GitActionEventKind::PhaseStarted { phase: *phase }),
        );
    }
}

fn replaced() -> WorkFailure {
    WorkFailure::said("the server following the git action was replaced")
}

#[test]
fn one_lost_past_its_commit_is_never_committed_again() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPushPr), &["menu.rs"]);
    work.take_asks();
    work.edit_field(WorkField::CommitMessage);
    work.set_text("fix: steady the menu".to_owned());
    work.finish_editing();
    let (_, follow) = begin(&mut work);
    hears(
        &mut work,
        &follow,
        &[GitActionPhase::Commit, GitActionPhase::Push],
    );
    fail(&mut work, &follow, replaced());
    // More is changed by the time it is read.
    let mut moved = ahead(&["bar.rs"]);
    moved.head_sha = Some("b".repeat(40));
    reads(&mut work, moved);
    assert_eq!(
        work.next_try(&place.at),
        Some(NextTry::From(GitActionPhase::Push))
    );
    assert_eq!(
        work.action_plan().expect("it may go on").steps(),
        [
            "Pushes steady-menu to origin (acme/widgets), where it isn't there already",
            "Opens a pull request into the default base, titled as it runs",
        ]
    );
    look(&mut work);
    work.retry_action();
    let ask = asked(&mut work, is_begin);
    let request = begun_with(&ask);
    assert_eq!(request.action, GitStackedAction::CreatePr);
    assert_eq!(request.commit_message, None);
    assert_eq!(request.file_paths, None);
    // Nor are its words kept for a commit made later.
    work.note_run_ended();
    let (message, _) = work
        .actions_reading()
        .expect("open")
        .message
        .expect("it committed");
    assert_eq!(message.text, "");
}

#[test]
fn one_lost_as_it_committed_goes_on_only_where_no_commit_was_made() {
    let lost = || {
        let (mut work, place) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
        work.take_asks();
        let (_, follow) = begin(&mut work);
        hears(&mut work, &follow, &[GitActionPhase::Commit]);
        fail(&mut work, &follow, replaced());
        (work, place)
    };
    // The branch is where it was, so nothing was committed.
    let (mut work, place) = lost();
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(
        work.next_try(&place.at),
        Some(NextTry::From(GitActionPhase::Commit))
    );
    look(&mut work);
    work.retry_action();
    assert_eq!(
        begun_with(&asked(&mut work, is_begin)).action,
        GitStackedAction::CommitPush
    );

    // It is not, so it may have been.
    let (mut work, place) = lost();
    let mut moved = ahead(&["bar.rs"]);
    moved.head_sha = Some("b".repeat(40));
    reads(&mut work, moved.clone());
    assert_eq!(work.next_try(&place.at), None);
    look(&mut work);
    work.activate_actions();
    assert!(!has_begun(&mut work));
    assert!(said(&work).starts_with("Whether it made its commit isn't known"));
    // Set out another, and what is left is for the Worktree to say.
    work.set_out_again();
    moved.unstaged.clear();
    reads(&mut work, moved);
    assert_eq!(
        work.actions_reading().expect("open").action,
        GitStackedAction::Push
    );
}

#[test]
fn one_that_may_have_committed_stays_unsure_through_a_try_that_is_refused() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
    work.take_asks();
    let (_, follow) = begin(&mut work);
    hears(&mut work, &follow, &[GitActionPhase::Commit]);
    fail(&mut work, &follow, replaced());
    reads(&mut work, tree(&["menu.rs"]));
    look(&mut work);
    work.retry_action();
    // It runs on there after all, so another is refused, and then it commits.
    let again = asked(&mut work, is_begin);
    fail(
        &mut work,
        &again,
        refused(
            GitActionErrorKind::ActionAlreadyRunning,
            "another git action is running in this worktree",
        ),
    );
    let mut moved = ahead(&["bar.rs"]);
    moved.head_sha = Some("b".repeat(40));
    reads(&mut work, moved);
    assert_eq!(work.next_try(&place.at), None);
    assert_eq!(work.action_plan(), None);
    look(&mut work);
    work.retry_action();
    assert!(!has_begun(&mut work));
}

#[test]
fn a_base_put_right_is_what_trying_again_merges_into() {
    let (mut work, _) = open(Some(GitStackedAction::CreatePr), &[]);
    work.read_tree(&place().at, place().root);
    reads(&mut work, ahead(&[]));
    let (_, follow) = begin(&mut work);
    stops_at(&mut work, &follow, GitActionPhase::Pr, outcome());
    reads(&mut work, ahead(&[]));
    work.edit_field(WorkField::BaseBranch);
    work.set_text("next".to_owned());
    work.finish_editing();
    assert_eq!(
        work.action_plan().expect("it may go on").steps()[1],
        "Opens a pull request into next, titled as it runs"
    );
    look(&mut work);
    work.retry_action();
    assert_eq!(
        begun_with(&asked(&mut work, is_begin))
            .base_branch
            .as_deref(),
        Some("next")
    );
}

#[test]
fn one_only_the_connection_was_lost_to_is_asked_after_before_anything_is_tried() {
    let (mut work, place) = open(Some(GitStackedAction::CommitPush), &["menu.rs"]);
    work.take_asks();
    let (_, follow) = begin(&mut work);
    hears(&mut work, &follow, &[GitActionPhase::Commit]);
    work.note_run_ended();
    assert_eq!(work.next_try(&place.at), Some(NextTry::AskAgain));
    work.activate_actions();
    let asks = work.take_asks();
    assert!(!asks.iter().any(|ask| is_begin(&ask.request)));
    let follow = asks
        .iter()
        .find(|ask| matches!(ask.request, WorkRequest::FollowAction { .. }))
        .expect("its server is asked what became of it");
    assert!(work.run(&place.at).expect("it goes on").is_under_way());
    // Told from its beginning, what was heard before is passed over.
    hears(
        &mut work,
        follow,
        &[GitActionPhase::Commit, GitActionPhase::Push],
    );
    answer(
        &mut work,
        follow,
        event(
            3,
            GitActionEventKind::ActionFinished {
                outcome: Box::new(GitActionOutcome {
                    commit: Some(committed()),
                    push: Some(pushed()),
                    ..outcome()
                }),
            },
        ),
    );
    assert_eq!(
        *work.run(&place.at).expect("it ended").standing(),
        RunStanding::Finished
    );
}

// ---- Words ----

#[test]
fn only_words_an_agent_wrote_are_regenerated() {
    let (mut work, _) = open(Some(GitStackedAction::CreatePr), &[]);
    work.take_asks();
    let words = |work: &PullRequestWork| {
        let reading = work.actions_reading().expect("open");
        let (title, body, _) = reading.pull_request.expect("it opens one");
        (title.text.to_owned(), body.text.to_owned())
    };
    work.edit_field(WorkField::PullRequestTitle);
    work.set_text("Mine".to_owned());
    work.finish_editing();
    work.write_copy_again();
    assert_eq!(
        said(&work),
        "Kept the title you wrote — clear it to have it regenerated"
    );
    let ask = asked(&mut work, is_draft);
    answer(&mut work, &ask, drafted("Not mine"));
    assert_eq!(
        words(&work),
        ("Mine".to_owned(), "## Summary\n- steady".to_owned())
    );
    work.edit_field(WorkField::PullRequestBody);
    work.set_text("Mine too".to_owned());
    work.finish_editing();
    work.write_copy_again();
    assert!(work.take_asks().is_empty(), "there is nothing to write");
    assert_eq!(
        said(&work),
        "Kept the title and description you wrote — clear them to have them regenerated"
    );
    assert_eq!(words(&work), ("Mine".to_owned(), "Mine too".to_owned()));
}

#[test]
fn nothing_is_written_of_changes_a_session_is_making() {
    let (mut work, _) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    work.take_asks();
    work.set_busy(vec!["Redraw the bar".to_owned()]);
    work.write_copy_again();
    assert!(work.take_asks().is_empty());
    assert!(said(&work).starts_with("“Redraw the bar” is working in this worktree"));
}

/// How many times each of a commit message and a pull request's words are
/// among what is asked now.
fn words_asked(work: &mut PullRequestWork) -> (usize, usize) {
    let asks = work.take_asks();
    let count =
        |wanted: fn(&WorkRequest) -> bool| asks.iter().filter(|ask| wanted(&ask.request)).count();
    (count(is_message), count(is_draft))
}

/// The actions open over a Worktree a Session works in, read while it does.
fn open_over_a_working_session(preset: Option<GitStackedAction>) -> (PullRequestWork, Workplace) {
    let mut work = work();
    let place = place();
    stand(&mut work, &place, tree(&[]));
    work.take_asks();
    work.open_actions(place.clone(), preset, &["Redraw the bar".to_owned()]);
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(
        words_asked(&mut work),
        (0, 0),
        "nothing is written of changes being made"
    );
    (work, place)
}

#[test]
fn words_held_back_for_a_working_session_are_written_once_as_it_stops() {
    let (mut work, place) = open_over_a_working_session(Some(GitStackedAction::CommitPushPr));
    // Read again as it works, and told again that it does.
    work.set_busy(vec!["Redraw the bar".to_owned()]);
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, tree(&["menu.rs", "bar.rs"]));
    assert_eq!(words_asked(&mut work), (0, 0));

    // One read was under way as it stopped, which says nothing of how it
    // left things.
    work.read_tree(&place.at, place.root.clone());
    let before = asked(&mut work, is_tree);
    work.set_busy(Vec::new());
    answer(
        &mut work,
        &before,
        WorkResponse::WorkingTree(Box::new(tree(&[]))),
    );
    let asks = work.take_asks();
    assert!(!asks.iter().any(|ask| is_message(&ask.request)));
    let after = asks
        .iter()
        .find(|ask| is_tree(&ask.request))
        .expect("it is read as the Session left it");
    answer(
        &mut work,
        after,
        WorkResponse::WorkingTree(Box::new(tree(&["menu.rs", "bar.rs"]))),
    );
    assert_eq!(words_asked(&mut work), (1, 1), "each is asked for once");

    // Nor again, however often it is read or told of after.
    work.set_busy(Vec::new());
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, tree(&["menu.rs", "bar.rs"]));
    assert_eq!(words_asked(&mut work), (0, 0));
}

#[test]
fn words_held_back_are_written_however_the_stop_is_heard() {
    // The Worktree is read as the Session stops, and answered before the work
    // is told that it has.
    let (mut work, place) = open_over_a_working_session(Some(GitStackedAction::Commit));
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (0, 0));
    work.set_busy(Vec::new());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (1, 0));

    // It begins again before that is read: they wait for it once more.
    let (mut work, _) = open_over_a_working_session(Some(GitStackedAction::Commit));
    work.set_busy(Vec::new());
    work.set_busy(vec!["Redraw the bar".to_owned()]);
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (0, 0));
    work.set_busy(Vec::new());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (1, 0));
}

#[test]
fn words_held_back_are_not_written_over_the_readers_or_once_the_actions_close() {
    let (mut work, _) = open_over_a_working_session(Some(GitStackedAction::CommitPushPr));
    for (field, text) in [
        (WorkField::CommitMessage, "fix: mine"),
        (WorkField::PullRequestTitle, "Mine"),
    ] {
        work.edit_field(field);
        work.set_text(text.to_owned());
        work.finish_editing();
    }
    work.set_busy(Vec::new());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (0, 0));
    let reading = work.actions_reading().expect("open");
    assert_eq!(reading.message.expect("it commits").0.text, "fix: mine");

    let (mut work, place) = open_over_a_working_session(Some(GitStackedAction::CommitPushPr));
    work.close();
    work.set_busy(Vec::new());
    work.read_tree(&place.at, place.root.clone());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (0, 0), "nobody is there to read it");
}

#[test]
fn an_action_turned_to_while_a_session_works_has_its_words_written_as_it_stops() {
    let (mut work, _) = open_over_a_working_session(Some(GitStackedAction::Push));
    work.choose_action(GitStackedAction::Commit);
    assert_eq!(words_asked(&mut work), (0, 0));
    work.set_busy(Vec::new());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(words_asked(&mut work), (1, 0));

    // Turned from before it stops, they are written as it is turned back to.
    let (mut work, _) = open_over_a_working_session(Some(GitStackedAction::Commit));
    work.choose_action(GitStackedAction::Push);
    work.set_busy(Vec::new());
    assert!(work.take_asks().is_empty(), "a push needs no words");
    work.choose_action(GitStackedAction::Commit);
    assert_eq!(words_asked(&mut work), (1, 0));
}

#[test]
fn what_is_wanted_of_a_branch_a_session_has_yet_to_change_is_settled_as_it_does() {
    let mut work = work();
    let place = place();
    stand(&mut work, &place, tree(&[]));
    work.take_asks();
    work.open_actions(place, None, &["Redraw the bar".to_owned()]);
    reads(&mut work, tree(&[]));
    work.set_busy(Vec::new());
    reads(&mut work, tree(&["menu.rs"]));
    assert_eq!(
        work.actions_reading().expect("open").action,
        GitStackedAction::CommitPushPr
    );
    assert_eq!(words_asked(&mut work), (1, 1));
}

#[test]
fn words_say_what_they_follow() {
    let follows = |work: &PullRequestWork| {
        let reading = work.actions_reading().expect("open");
        reading.message.expect("it commits").1.follows
    };
    let (mut work, place) = open(Some(GitStackedAction::Commit), &["menu.rs"]);
    let ask = asked(&mut work, is_message);
    assert_eq!(follows(&work), None, "no server has said");
    work.set_writing_style(Some("Conventional Commits"));
    assert_eq!(follows(&work), Some("Conventional Commits"));
    // Where no Agent wrote them, they follow nothing.
    answer(&mut work, &ask, message("Change menu.rs", false));
    assert_eq!(follows(&work), None);
    work.edit_field(WorkField::CommitMessage);
    work.set_text("fix: mine".to_owned());
    assert_eq!(follows(&work), Some("yours"));
    // Another machine's Settings are not this one's to say.
    let mut there = place;
    there.at.origin = Outlook::Remote("studio".to_owned());
    work.open_actions(there, Some(GitStackedAction::Commit), &[]);
    assert_eq!(follows(&work), None);
}

// ---- Checking a pull request out ----

fn from() -> CheckoutFrom {
    CheckoutFrom {
        origin: Outlook::Local,
        directory: root().to_path_buf(),
        place: Some(place()),
    }
}

fn worktree(branch: &str, kind: CheckoutKind) -> CheckoutSummary {
    let directory = root().join(branch.replace('/', "-"));
    CheckoutSummary {
        association: CheckoutAssociation {
            recovery_revision: None,
            reclaim: None,
            id: CheckoutId::from_root(&repository(), &directory),
            repository: repository(),
            root: directory,
            kind,
        },
        revision: Some(CheckoutRevision::Branch {
            name: branch.to_owned(),
            commit: None,
        }),
        availability: SourceControlAvailability::Available,
    }
}

fn checked_out(number: u64) -> WorkResponse {
    WorkResponse::CheckedOut(Box::new(PullRequestCheckout {
        pull_request: resolved(number),
        execution_directory: ExecutionDirectory {
            path: root().join("pr"),
        },
        branch: "steady-menu".to_owned(),
        is_on_pr_head: true,
        reused_worktree: false,
        pushable: false,
        link: SessionPullRequestLink {
            source: PullRequestLinkSource::Checkout,
            ..link(number)
        },
        suggested_prompt: String::new(),
    }))
}

fn is_checkout(request: &WorkRequest) -> bool {
    matches!(request, WorkRequest::CheckOut(_))
}

/// The checkout sheet with `reference` found as `found`, and the
/// Repository's Worktrees `worktrees`.
fn found(
    reference: &str,
    found: ResolvedPullRequest,
    worktrees: Vec<CheckoutSummary>,
) -> PullRequestWork {
    let mut work = work();
    work.open_checkout(from(), Some(reference.to_owned()));
    for ask in work.take_asks() {
        let response = match &ask.request {
            WorkRequest::ResolvePullRequest(request) => {
                assert_eq!(request.reference, reference);
                WorkResponse::PullRequest(Box::new(found.clone()))
            }
            WorkRequest::Worktrees(_) => WorkResponse::Worktrees(Box::new(ResolvedWorkspace {
                checkouts: worktrees.clone(),
                ..ResolvedWorkspace::directory(root().to_path_buf())
            })),
            WorkRequest::WorkingTree { .. } => {
                WorkResponse::WorkingTree(Box::new(tree(&["menu.rs"])))
            }
            other => panic!("not asked to check one out: {other:?}"),
        };
        answer(&mut work, &ask, response);
    }
    work
}

#[test]
fn a_pull_request_goes_to_the_worktree_that_has_it_or_a_new_one_or_here() {
    let rows = |work: &PullRequestWork| {
        work.destinations()
            .into_iter()
            .map(|row| (row.destination, row.chosen))
            .collect::<Vec<_>>()
    };
    use CheckoutDestination::{Local, NewWorktree, ReuseWorktree};
    let mut work = found("gh pr checkout 159", resolved(159), Vec::new());
    assert_eq!(rows(&work), [(NewWorktree, true), (Local, false)]);
    assert!(
        work.destinations()[1].caution.is_some(),
        "what is changed here keeps it from switching"
    );
    work.next_destination(true);
    work.activate_checkout();
    let ask = asked(&mut work, is_checkout);
    let WorkRequest::CheckOut(request) = &ask.request else {
        unreachable!();
    };
    assert_eq!(request.mode, PullRequestCheckoutMode::Local);
    // The very one shown is checked out, whatever its number reads as.
    assert_eq!(request.reference, named(159).page());

    let there = found(
        "#159",
        resolved(159),
        vec![worktree("steady-menu", CheckoutKind::Linked)],
    );
    assert_eq!(rows(&there), [(ReuseWorktree, true), (Local, false)]);
    // The main Worktree is not one a checkout into a Worktree reuses.
    let main = found(
        "#159",
        resolved(159),
        vec![worktree("steady-menu", CheckoutKind::Main)],
    );
    assert_eq!(rows(&main), [(NewWorktree, true), (Local, false)]);

    // A fork's branch of a name this repository also has is another branch.
    let mut fork = resolved(164);
    fork.is_cross_repository = true;
    fork.head_repository = Some("maya/widgets".to_owned());
    let same_name = found(
        "#164",
        fork.clone(),
        vec![worktree("steady-menu", CheckoutKind::Linked)],
    );
    assert_eq!(rows(&same_name)[0], (NewWorktree, true));
    let aside = found(
        "#164",
        fork,
        vec![worktree("pr/164-steady-menu", CheckoutKind::Linked)],
    );
    assert_eq!(rows(&aside)[0], (ReuseWorktree, true));
}

#[test]
fn a_fork_says_whether_it_may_be_pushed_to() {
    let mut fork = resolved(164);
    fork.is_cross_repository = true;
    fork.head_repository = Some("maya/widgets".to_owned());
    let words = |pull_request: ResolvedPullRequest| {
        found("#164", pull_request, Vec::new())
            .checkout()
            .and_then(CheckoutSheet::found)
            .and_then(|found| found.fork)
            .map(|fork| fork.words())
    };
    assert_eq!(
        words(fork.clone()).as_deref(),
        Some("From maya/widgets · read-only: you can't push to its branch")
    );
    fork.maintainer_can_modify = true;
    assert_eq!(
        words(fork).as_deref(),
        Some("From maya/widgets · maintainers may push to its branch")
    );
    assert_eq!(words(resolved(164)), None);
}

#[test]
fn what_is_found_is_of_what_is_written_and_a_failure_leaves_it_written() {
    let mut work = work();
    work.open_checkout(from(), Some("#15".to_owned()));
    let first = asked(&mut work, is_resolve);
    work.set_text("#159".to_owned());
    answer(
        &mut work,
        &first,
        WorkResponse::PullRequest(Box::new(resolved(15))),
    );
    let sheet = work.checkout().expect("open");
    assert!(sheet.found().is_none() && !sheet.is_finding());
    work.activate_checkout();
    let second = asked(&mut work, is_resolve);
    fail(
        &mut work,
        &second,
        WorkFailure {
            forge: Some(ForgeErrorKind::RateLimited {
                retry_at: Some(SessionTimestamp(NOW.0 + 90_000)),
                secondary: false,
            }),
            ..WorkFailure::said("wait")
        },
    );
    let sheet = work.checkout().expect("open");
    assert_eq!(sheet.reference(), "#159");
    assert!(
        sheet
            .problem()
            .expect("why")
            .message
            .contains("resuming in 2m")
    );
    assert_eq!(
        work.changes_at(None),
        Some(SessionTimestamp(NOW.0 + 30_000)),
        "the countdown wakes its reader only as it reads otherwise"
    );
}

#[test]
fn checked_out_it_begins_a_session_where_its_reader_waits_and_is_only_said_where_not() {
    let mut waiting = found("#159", resolved(159), Vec::new());
    waiting.activate_checkout();
    waiting.activate_checkout();
    let ask = asked(&mut waiting, is_checkout);
    let start = answer(&mut waiting, &ask, checked_out(159)).expect("it is begun from");
    assert_eq!(start.directory.path, root().join("pr"));
    assert_eq!(start.link.source, PullRequestLinkSource::Checkout);
    assert_eq!(
        start.note,
        Some("Read-only: pushes don't reach this pull request")
    );
    assert!(!waiting.is_open());

    let mut left = found("#159", resolved(159), Vec::new());
    left.activate_checkout();
    let ask = asked(&mut left, is_checkout);
    left.step_back();
    assert_eq!(
        answer(&mut left, &ask, checked_out(159)),
        None,
        "a reader who went elsewhere is left there"
    );
    let told = left.take_said().remove(0);
    assert!(told.text.starts_with("#159 is checked out in "));
    assert!(told.of.is_some(), "its session is named");

    let mut refused = found("#159", resolved(159), Vec::new());
    refused.activate_checkout();
    let ask = asked(&mut refused, is_checkout);
    fail(
        &mut refused,
        &ask,
        WorkFailure::said("the branch is checked out in the main worktree"),
    );
    let sheet = refused.checkout().expect("still open");
    assert!(!sheet.is_checking_out() && sheet.found().is_some());
    assert_eq!(
        sheet.problem().expect("why").message,
        "The branch is checked out in the main worktree"
    );
}

#[test]
fn explicitly_linking_referenced_items_requests_manual_links() {
    let mut links = links(vec![link(142)]);
    links.pull_requests[0].source = PullRequestLinkSource::Referenced;
    links.issues[0].source = IssueLinkSource::Referenced;

    let mut work = work();
    work.open_links(&links);
    work.open_link_form();
    work.set_text(named(142).page());
    work.submit_link(&links);
    assert!(
        matches!(asked(&mut work,is_links).request, WorkRequest::LinkPullRequest {request,..} if request.source == PullRequestLinkSource::Manual)
    );

    let mut issue_work = PullRequestWork::default();
    issue_work.open_links(&links);
    issue_work.open_link_form();
    issue_work.set_text(links.issues[0].url.clone());
    issue_work.submit_link(&links);
    let lookup = asked(&mut issue_work, |request| {
        matches!(request, WorkRequest::ResolveIssueUrl(_))
    });
    answer_with(
        &mut issue_work,
        &links,
        &lookup,
        WorkResponse::IssueUrl(Box::new(shaman_protocol::ResolvedIssueUrl {
            issue: issue("7"),
            display_key: "#7".into(),
            writable: true,
            workspace_ids: vec![links.workspace.clone()],
        })),
    );
    assert!(
        matches!(asked(&mut issue_work,is_links).request, WorkRequest::LinkIssue {request,..} if request.source == IssueLinkSource::Manual)
    );
}
