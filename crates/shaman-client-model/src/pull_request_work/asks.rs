//! What the work on pull requests asks of the Servers it is done on, and
//! what they answer. Every ask is numbered, and its answer carries the number
//! back, so an answer settles the ask it is to and nothing else. Following a
//! stacked git action is one ask answered many times, once for each thing
//! heard of the action, all under its number.

use std::path::PathBuf;

use shaman_protocol::{
    BranchPullRequestStatus, BranchPullRequestStatusRequest, CheckoutPullRequestRequest,
    ForgeErrorKind, GenerateCommitMessageRequest, GeneratePullRequestDraftRequest,
    GeneratedCommitMessage, GeneratedPullRequestDraft, GitActionError, GitActionEvent, GitActionId,
    IssueErrorKind, IssueScopes, IssueStatuses, IssueStatusesRequest, LinkPullRequestRequest,
    LinkSessionIssueRequest, Outlook, PullRequestCheckout, PullRequestRef, PullRequestStatuses,
    ResolvePullRequestRequest, ResolveWorkspaceRequest, ResolvedIssueUrl, ResolvedPullRequest,
    ResolvedWorkspace, SessionId, SessionIssueLinks, SessionPullRequestLinks, SessionTimestamp,
    StackedGitActionRequest, UnlinkPullRequestRequest, UnlinkSessionIssueRequest,
    UnwatchPullRequestRequest, WatchPullRequestAnswer, WatchPullRequestRequest, WorkingTreeStatus,
};

use crate::{
    forge_guidance::{ErrorGuidance, Guidance, GuidanceContext, GuidancePresentation},
    issues::plain,
    status::StatusRole,
};

/// One ask of the Server `origin` names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkAsk {
    /// Which ask this is, the later the higher, which its answer carries
    /// back.
    pub id: u64,
    pub origin: Outlook,
    pub request: WorkRequest,
}

/// What an ask asks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkRequest {
    /// `POST /v1/composer/references`.
    References(shaman_protocol::ReferenceSearchRequest),
    /// `POST /v1/git/working-tree-status`.
    WorkingTree { directory: PathBuf },
    /// `POST /v1/git/branch-pr-status`.
    BranchPullRequest(BranchPullRequestStatusRequest),
    /// `POST /v1/pull-requests/statuses`, each with its checks by name.
    Checks { pull_requests: Vec<PullRequestRef> },
    /// `POST /v1/issues/statuses`.
    IssueStatuses(IssueStatusesRequest),
    /// `GET /v1/issues/scopes`, which says where an issue named by its number
    /// alone is.
    IssueScopes,
    /// `POST /v1/issues/resolve-url`.
    ResolveIssueUrl(String),
    /// `POST /v1/sessions/{session_id}/issues`.
    LinkIssue {
        session_id: SessionId,
        request: Box<LinkSessionIssueRequest>,
    },
    /// `DELETE /v1/sessions/{session_id}/issues`.
    UnlinkIssue {
        session_id: SessionId,
        request: UnlinkSessionIssueRequest,
    },
    /// `POST /v1/git/resolve-pr`.
    ResolvePullRequest(ResolvePullRequestRequest),
    /// `POST /v1/sessions/{session_id}/pull-requests`.
    LinkPullRequest {
        session_id: SessionId,
        request: LinkPullRequestRequest,
    },
    /// `DELETE /v1/sessions/{session_id}/pull-requests`.
    UnlinkPullRequest {
        session_id: SessionId,
        request: UnlinkPullRequestRequest,
    },
    /// `PUT /v1/sessions/{session_id}/pull-requests/watch`.
    Watch {
        session_id: SessionId,
        request: WatchPullRequestRequest,
    },
    /// `DELETE /v1/sessions/{session_id}/pull-requests/watch`.
    Unwatch {
        session_id: SessionId,
        request: UnwatchPullRequestRequest,
    },
    /// `GET /v1/sessions/{session_id}/watches`.
    SessionWatches { session_id: SessionId },
    /// `PUT /v1/sessions/{session_id}/watches`.
    WatchWorkflowRun {
        session_id: SessionId,
        request: shaman_protocol::WatchWorkflowRunRequest,
    },
    /// `DELETE /v1/sessions/{session_id}/watches`.
    StopServerWatch {
        session_id: SessionId,
        request: shaman_protocol::StopServerWatchRequest,
    },
    /// `POST /v1/git/generate-commit-message`.
    WriteCommitMessage(GenerateCommitMessageRequest),
    /// `POST /v1/git/generate-pr-draft`.
    WritePullRequest(GeneratePullRequestDraftRequest),
    /// `POST /v1/git/stacked-actions`.
    BeginAction(Box<StackedGitActionRequest>),
    /// `GET /v1/git/stacked-actions/{action_id}/events` from its first event,
    /// taken up again past the last one heard whenever the stream is lost.
    FollowAction { action_id: GitActionId },
    /// `POST /v1/git/stacked-actions/{action_id}/cancel`.
    CancelAction { action_id: GitActionId },
    /// `POST /v1/workspaces/resolve`, which lists a Repository's Worktrees.
    Worktrees(ResolveWorkspaceRequest),
    /// `POST /v1/git/checkout-pr`.
    CheckOut(CheckoutPullRequestRequest),
}

/// What a Server answered, by what it was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkResponse {
    References(shaman_protocol::ReferenceSearchResults),
    WorkingTree(Box<WorkingTreeStatus>),
    BranchPullRequest(Box<BranchPullRequestStatus>),
    Checks(PullRequestStatuses),
    IssueStatuses(IssueStatuses),
    IssueScopes(IssueScopes),
    IssueUrl(Box<ResolvedIssueUrl>),
    /// What `LinkIssue` and `UnlinkIssue` answer.
    IssueLinks(SessionIssueLinks),
    PullRequest(Box<ResolvedPullRequest>),
    /// What `LinkPullRequest`, `UnlinkPullRequest` and `Unwatch` answer.
    PullRequestLinks(SessionPullRequestLinks),
    Watched(Box<WatchPullRequestAnswer>),
    SessionWatches(shaman_protocol::SessionWatches),
    CommitMessage(Box<GeneratedCommitMessage>),
    PullRequestDraft(Box<GeneratedPullRequestDraft>),
    ActionBegun(GitActionId),
    /// One thing a followed action did.
    ActionEvent(Box<GitActionEvent>),
    ActionCancelled,
    Worktrees(Box<ResolvedWorkspace>),
    CheckedOut(Box<PullRequestCheckout>),
}

/// What the ask numbered `id` came to, or, of an action followed, one more
/// thing heard of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkAnswer {
    pub id: u64,
    pub result: Result<WorkResponse, WorkFailure>,
}

/// Why an ask failed: the kind the Server said, where it said one, and its
/// words.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkFailure {
    pub forge: Option<ForgeErrorKind>,
    pub issue: Option<IssueErrorKind>,
    pub git: Option<Box<GitActionError>>,
    pub message: String,
    /// Whether no Server answered at all, so whether it did what was asked is
    /// not known.
    pub unanswered: bool,
}

impl WorkFailure {
    /// A failure of which no more than `message` is known.
    pub fn said(message: impl Into<String>) -> Self {
        Self {
            message: plain::one_line(&message.into()),
            ..Self::default()
        }
    }

    /// The failure as its reader is told it, of `origin`'s Server: the
    /// centralized guidance where a Forge said why, and otherwise the Server's
    /// own words, naming the Remote where it is one.
    pub fn guidance(
        &self,
        origin: &Outlook,
        host: Option<&str>,
        now: SessionTimestamp,
    ) -> Guidance {
        let context = match origin {
            Outlook::Local => GuidanceContext::local(host, now),
            Outlook::Remote(name) => GuidanceContext::remote(name, host, now),
        }
        .with_said(&self.message);
        if let Some(kind) = &self.forge {
            return kind.guidance(&context);
        }
        if let Some(kind) = &self.issue {
            return kind.guidance(&context);
        }
        let message = plain::one_line(&self.message);
        Guidance {
            message: match origin.remote_name() {
                // What a Server answered is of the work, not of reaching it.
                Some(remote) if self.unanswered => {
                    format!("{remote} couldn't answer: {message}")
                }
                _ => capitalized(&message),
            },
            role: StatusRole::Error,
            presentation: GuidancePresentation::Inline,
            action: None,
            alternative: None,
            resumes_at: None,
            cached_cue: None,
        }
    }
}

/// `sentence` beginning with a capital, as one said on a line of its own
/// does: a Server words its refusals to stand within another sentence.
pub(super) fn capitalized(sentence: &str) -> String {
    let mut letters = sentence.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}
