//! A Session's work on pull requests with no Server behind it: what it links, how its Worktree stands, and what each of
//! the work's asks is answered, for the scenes and the tests.

use shaman_client_model::pull_request_work::{
    WorkAnswer, WorkAsk, WorkFailure, WorkRequest, WorkResponse,
};
use shaman_protocol::{
    BranchPullRequest, BranchPullRequestStatus, CheckoutKind, CopyProvenance, ExecutionDirectory,
    ForgeKind, GeneratedCommitMessage, GeneratedPullRequestDraft, GitActionEvent,
    GitActionEventKind, GitActionId, IssueLinkSource, IssueStatuses, PullRequestCheck,
    PullRequestCheckState, PullRequestCheckout, PullRequestChecksState, PullRequestLinkSource,
    PullRequestMergeability, PullRequestRef, PullRequestReviewDecision, PullRequestSnapshot,
    PullRequestState, PullRequestStatus, PullRequestStatuses, PullRequestWatchSummary,
    PullRequestWatchUntil, PushTarget, ResolvedPullRequest, Session, SessionIssueLink,
    SessionPullRequestLink, SessionPullRequestLinks, SessionSnapshot, SessionTimestamp,
    WorkingTreeChange, WorkingTreeFile, WorkingTreeStatus,
};

use super::MINUTE;
use crate::window::Window;

/// The branch the Session works on, and the pull request it has.
pub(crate) const BRANCH: &str = "steady-menu";
pub(crate) const NUMBER: u64 = 142;
pub(crate) const TITLE: &str = "Keep the scope menu clear of the band";
pub(crate) const TEMPLATE: &str = ".github/PULL_REQUEST_TEMPLATE.md";

/// The branch a pull request checked out stands on, and the Worktree made for it.
pub(crate) const CHECKED_OUT: &str = "pr/159-proxy-bypass";

pub(crate) fn checked_out_at() -> std::path::PathBuf {
    super::workspace()
        .join(".worktrees")
        .join("pr-159-proxy-bypass")
}

pub(crate) fn named(number: u64) -> PullRequestRef {
    PullRequestRef {
        forge: ForgeKind::GitHub,
        host: "github.com".to_owned(),
        repository: "acme/widgets".to_owned(),
        number,
    }
}

pub(crate) fn snapshot(title: &str, now: SessionTimestamp) -> PullRequestSnapshot {
    PullRequestSnapshot {
        state: PullRequestState::Open,
        is_draft: false,
        title: title.to_owned(),
        head_branch: BRANCH.to_owned(),
        base_branch: "main".to_owned(),
        author: Some("octocat".to_owned()),
        checks_state: PullRequestChecksState::Pending,
        review_decision: PullRequestReviewDecision::ReviewRequired,
        mergeability: PullRequestMergeability::Mergeable,
        additions: 62,
        deletions: 14,
        changed_files: 4,
        updated_at: super::before(now, 9 * MINUTE),
        synced_at: super::before(now, MINUTE),
    }
}

pub(crate) fn link(number: u64, title: &str, now: SessionTimestamp) -> SessionPullRequestLink {
    SessionPullRequestLink {
        pull_request: named(number),
        url: Some(named(number).page()),
        source: PullRequestLinkSource::Created,
        linked_at: super::before(now, number * MINUTE),
        snapshot: Some(snapshot(title, now)),
        watch: None,
    }
}

/// `link` as `edit` leaves what was last read of it.
pub(crate) fn read(
    mut link: SessionPullRequestLink,
    edit: impl FnOnce(&mut PullRequestSnapshot),
) -> SessionPullRequestLink {
    edit(link.snapshot.as_mut().expect("it was read"));
    link
}

/// `link` watched until `until`, holding its Session monitoring for four minutes where `holding`.
pub(crate) fn watched(
    mut link: SessionPullRequestLink,
    until: PullRequestWatchUntil,
    holding: bool,
    now: SessionTimestamp,
) -> SessionPullRequestLink {
    link.watch = Some(PullRequestWatchSummary {
        until,
        holding,
        checks_pending: Some(holding),
        started_at: super::before(now, 30 * MINUTE),
        holding_since: holding.then(|| super::before(now, 4 * MINUTE)),
        last_checked_at: Some(super::before(now, 2 * MINUTE)),
    });
    link
}

pub(crate) fn issue_link(now: SessionTimestamp) -> SessionIssueLink {
    SessionIssueLink {
        issue: super::issues::scope("acme/widgets").issue("128"),
        display_key: "#128".to_owned(),
        title: "The scope menu opens over the band and can't be pressed".to_owned(),
        url: "https://github.com/acme/widgets/issues/128".to_owned(),
        source: IssueLinkSource::Created,
        linked_at: super::before(now, 60 * MINUTE),
    }
}

/// `session` working in a Worktree of its own on [`BRANCH`].
pub(crate) fn on_the_branch(mut session: Session) -> Session {
    session.checkout = Some(super::worktree(super::workspace(), CheckoutKind::Linked));
    session
}

/// What the Servers behind the window would say.
pub(crate) struct World {
    pub(crate) now: SessionTimestamp,
    /// How the Session's Worktree stands.
    pub(crate) tree: WorkingTreeStatus,
    /// The pull request its branch has.
    pub(crate) branch: Option<PullRequestSnapshot>,
    /// Why no Agent wrote the words asked for, where none did.
    pub(crate) fallback: Option<String>,
    /// What a reference written is found to name.
    pub(crate) found: Result<ResolvedPullRequest, WorkFailure>,
    /// Whether the pull request found has a Worktree already.
    pub(crate) has_worktree: bool,
    /// Why beginning an action is refused, where it is.
    pub(crate) begins: Result<(), WorkFailure>,
    /// What the Session links, as an answer to a change of it says.
    pub(crate) links: Vec<SessionPullRequestLink>,
}

impl World {
    pub(crate) fn new(now: SessionTimestamp) -> World {
        let association = super::worktree(super::workspace(), CheckoutKind::Linked);
        let target = PushTarget {
            remote: "origin".to_owned(),
            branch: None,
            host: Some("github.com".to_owned()),
            repository: Some("acme/widgets".to_owned()),
        };
        World {
            now,
            tree: WorkingTreeStatus {
                repository_id: association.repository,
                branch: Some(BRANCH.to_owned()),
                head_sha: Some("a".repeat(40)),
                staged: Vec::new(),
                unstaged: changed(&["src/band.rs", "src/menu.rs", "src/window.rs"]),
                untracked: vec!["tests/menu.rs".to_owned()],
                is_default_branch: false,
                has_upstream: true,
                upstream_ref: Some(format!("origin/{BRANCH}")),
                ahead_count: 0,
                behind_count: 0,
                ahead_of_default_count: 2,
                default_base_branch: Some("origin/main".to_owned()),
                shipped_by_merged_pr: false,
                pull_request: None,
                push_target: Some(target.clone()),
                new_branch_push_target: Some(target),
                base_branches: vec!["main".to_owned(), "release/0.9".to_owned()],
            },
            branch: None,
            fallback: None,
            found: Ok(ResolvedPullRequest {
                pull_request: named(159),
                url: named(159).page(),
                snapshot: PullRequestSnapshot {
                    head_branch: "proxy-bypass".to_owned(),
                    author: Some("mira-chen".to_owned()),
                    checks_state: PullRequestChecksState::Success,
                    ..snapshot("Fix the outbound proxy bypass for self-hosted hosts", now)
                },
                head_sha: "b".repeat(40),
                head_repository: Some("mira-chen/widgets".to_owned()),
                is_cross_repository: true,
                maintainer_can_modify: true,
                base_remote: Some("origin".to_owned()),
                body: String::new(),
            }),
            has_worktree: false,
            begins: Ok(()),
            links: Vec::new(),
        }
    }

    fn provenance(&self) -> CopyProvenance {
        CopyProvenance {
            generated_by_errand: self.fallback.is_none(),
            fallback_reason: self.fallback.clone(),
        }
    }

    /// What `ask` comes to, or nothing where it is left unanswered: an action followed says what a test has it say.
    pub(crate) fn answer(&self, ask: &WorkAsk) -> Option<Result<WorkResponse, WorkFailure>> {
        Some(Ok(match &ask.request {
            WorkRequest::References(request) => {
                let issue = issue_link(self.now);
                let pages = [(issue.url, issue.title), (named(NUMBER).page(), TITLE.to_owned())];
                let entries = pages.into_iter()
                    .filter_map(|(url, title)| {
                        let target = shaman_protocol::ComposerReference::of_page(&url)?;
                        (request.token == "#" || request.token == target.display_key)
                            .then_some(shaman_protocol::ComposerReference {
                                title: Some(title),
                                state: Some("Open".to_owned()),
                                ..target
                            })
                    }).collect();
                WorkResponse::References(shaman_protocol::ReferenceSearchResults {
                hosts: vec!["github.com".into()],
                    host: "github.com".to_owned(),
                    repository: "acme/widgets".to_owned(),
                    entries,
                })
            }
            WorkRequest::WorkingTree { .. } => {
                WorkResponse::WorkingTree(Box::new(self.tree.clone()))
            }
            WorkRequest::BranchPullRequest(_) => {
                WorkResponse::BranchPullRequest(Box::new(BranchPullRequestStatus {
                    repository_id: self.tree.repository_id.clone(),
                    branch: BRANCH.to_owned(),
                    pull_request: self.branch.clone().map(|snapshot| BranchPullRequest {
                        pull_request: named(NUMBER),
                        url: named(NUMBER).page(),
                        head_sha: "a".repeat(40),
                        snapshot,
                    }),
                    checked_at: self.now,
                    problem: None,
                }))
            }
            WorkRequest::Checks { pull_requests } => WorkResponse::Checks(PullRequestStatuses {
                statuses: pull_requests
                    .iter()
                    .map(|pull_request| PullRequestStatus {
                        pull_request: pull_request.clone(),
                        url: None,
                        checks: Some(checks()),
                        problem: None,
                        snapshot: None,
                    })
                    .collect(),
            }),
            WorkRequest::IssueStatuses(_) => WorkResponse::IssueStatuses(IssueStatuses {
                statuses: Vec::new(),
            }),
            WorkRequest::WriteCommitMessage(_) => {
                WorkResponse::CommitMessage(Box::new(GeneratedCommitMessage {
                    subject: "fix(menu): keep the scope menu clear of the band".to_owned(),
                    body: "It opened beneath the pointer, over the band.".to_owned(),
                    branch: None,
                    provenance: self.provenance(),
                }))
            }
            WorkRequest::WritePullRequest(_) => {
                WorkResponse::PullRequestDraft(Box::new(GeneratedPullRequestDraft {
                    title: TITLE.to_owned(),
                    body: "## Why\n\nThe menu opened over the band, where nothing in it could be pressed."
                        .to_owned(),
                    base_branch: "main".to_owned(),
                    template: Some(TEMPLATE.to_owned()),
                    provenance: self.provenance(),
                }))
            }
            WorkRequest::ResolvePullRequest(_) => match &self.found {
                Ok(found) => WorkResponse::PullRequest(Box::new(found.clone())),
                Err(failure) => return Some(Err(failure.clone())),
            },
            WorkRequest::Worktrees(_) => {
                let mut read =
                    super::in_a_repository(&super::workspace(), &super::workspace(), BRANCH);
                if self.has_worktree
                    && let Ok(found) = &self.found
                {
                    let root = checked_out_at();
                    read.checkouts.push(shaman_protocol::CheckoutSummary {
                        association: super::worktree(root, CheckoutKind::Linked),
                        revision: Some(shaman_protocol::CheckoutRevision::Branch {
                            name: format!(
                                "pr/{}-{}",
                                found.pull_request.number, found.snapshot.head_branch
                            ),
                            commit: None,
                        }),
                        ..read.checkouts[0].clone()
                    });
                }
                WorkResponse::Worktrees(Box::new(read))
            }
            WorkRequest::CheckOut(_) => {
                let found = self.found.clone().ok()?;
                let mut link = link(
                    found.pull_request.number,
                    &found.snapshot.title,
                    self.now,
                );
                link.source = PullRequestLinkSource::Checkout;
                WorkResponse::CheckedOut(Box::new(PullRequestCheckout {
                    pushable: !found.is_cross_repository || found.maintainer_can_modify,
                    pull_request: found,
                    execution_directory: ExecutionDirectory {
                        path: checked_out_at(),
                    },
                    branch: CHECKED_OUT.to_owned(),
                    is_on_pr_head: true,
                    reused_worktree: self.has_worktree,
                    link,
                    suggested_prompt: String::new(),
                }))
            }
            WorkRequest::LinkPullRequest { .. }
            | WorkRequest::UnlinkPullRequest { .. }
            | WorkRequest::Unwatch { .. } => {
                WorkResponse::PullRequestLinks(SessionPullRequestLinks {
                    linked_pull_requests: self.links.clone(),
                })
            }
            WorkRequest::SessionWatches { .. } => {
                use shaman_protocol::{ServerWatchSummary, SessionWatches, WatchKind};
                WorkResponse::SessionWatches(SessionWatches {
                    watches: vec![
                        ServerWatchSummary {
                            id: "pr-142".to_owned(),
                            kind: WatchKind::PullRequest,
                            description: format!("acme/widgets #{NUMBER}"),
                            status: "Waiting for checks".to_owned(),
                            url: Some(named(NUMBER).page()),
                            started_at: self.now,
                        },
                        ServerWatchSummary {
                            id: "run-42".to_owned(),
                            kind: WatchKind::WorkflowRun,
                            description: "Release · main".to_owned(),
                            status: "Waiting for approval".to_owned(),
                            url: Some("https://github.com/acme/widgets/actions/runs/42".to_owned()),
                            started_at: self.now,
                        },
                    ],
                    detail: None,
                })
            }
            WorkRequest::Watch { .. } => {
                WorkResponse::Watched(Box::new(shaman_protocol::WatchPullRequestAnswer {
                    linked_pull_requests: self.links.clone(),
                    already_ended_state: None,
                }))
            }
            WorkRequest::BeginAction(_) => match &self.begins {
                Ok(()) => WorkResponse::ActionBegun(GitActionId(uuid::Uuid::nil())),
                Err(failure) => return Some(Err(failure.clone())),
            },
            _ => return None,
        }))
    }

    /// Answers what the window's model asks until it asks nothing it is answered, and what is left.
    pub(crate) fn settle(&mut self, window: &mut Window) -> Vec<WorkAsk> {
        let mut left = Vec::new();
        loop {
            window.settle_work();
            let asks = window.model.take_work_asks();
            // How the pull requests stand is the links' own to say here.
            window.model.take_pull_request_asks();
            if asks.is_empty() {
                return left;
            }
            for ask in asks {
                match self.answer(&ask) {
                    Some(result) => {
                        window
                            .model
                            .take_work_answer(WorkAnswer { id: ask.id, result });
                    }
                    None => left.push(ask),
                }
            }
        }
    }
}

pub(crate) fn changed(paths: &[&str]) -> Vec<WorkingTreeFile> {
    paths
        .iter()
        .map(|path| WorkingTreeFile {
            path: (*path).to_owned(),
            change: WorkingTreeChange::Modified,
        })
        .collect()
}

fn checks() -> Vec<PullRequestCheck> {
    [
        ("fmt and clippy", PullRequestCheckState::Success, true),
        ("tests (linux)", PullRequestCheckState::Pending, true),
        ("tests (windows)", PullRequestCheckState::Failure, true),
        ("docs", PullRequestCheckState::Skipped, false),
    ]
    .into_iter()
    .map(|(name, state, required)| PullRequestCheck {
        name: name.to_owned(),
        state,
        required,
        url: None,
    })
    .collect()
}

/// One thing an action followed says, the `seq`th.
pub(crate) fn event(seq: u64, event: GitActionEventKind) -> WorkResponse {
    WorkResponse::ActionEvent(Box::new(GitActionEvent {
        seq,
        at: SessionTimestamp(seq),
        event,
    }))
}

/// `snapshot` of a Session on [`BRANCH`] linking `pull_requests` and `issues`, opened in `window`.
pub(crate) fn open(
    window: &mut Window,
    mut snapshot: SessionSnapshot,
    pull_requests: Vec<SessionPullRequestLink>,
    issues: Vec<SessionIssueLink>,
) {
    let association = snapshot
        .session
        .checkout
        .clone()
        .expect("it works in a Worktree");
    super::reads_branch(
        window,
        &shaman_protocol::Outlook::Local,
        &association,
        BRANCH,
    );
    snapshot.linked_pull_requests = pull_requests;
    snapshot.linked_issues = issues;
    super::open(window, snapshot);
}
