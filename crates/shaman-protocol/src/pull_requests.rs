//! Pull requests as a Server reads them of its Forge Hosts and ties them to
//! its Sessions (ADR-0109): which pull request a branch has open, the
//! working-tree status a branch's actions are offered from, a pull request
//! resolved from what a person wrote and checked out to work on, and the
//! Pull Request Links a Session carries.
//!
//! Everything here crosses a Pairing, so it is held to ADR-0078: every enum
//! an answer carries reads a kind it does not know as `Unknown`, and every
//! field added after a type's first release is defaulted.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    ExecutionDirectory, ForgeErrorKind, ForgeKind, RepositoryId, SessionId, SessionTimestamp,
    WorkspaceId, forge::readable_forge_error, forge_host_name,
};

/// Where a Server answers the working-tree status of a directory's branch.
pub const GIT_WORKING_TREE_STATUS_PATH: &str = "/v1/git/working-tree-status";
/// Where a Server answers, and refreshes, which pull request a branch has.
pub const GIT_BRANCH_PR_STATUS_PATH: &str = "/v1/git/branch-pr-status";
/// Where a Server resolves what a person wrote into a pull request.
pub const GIT_RESOLVE_PR_PATH: &str = "/v1/git/resolve-pr";
/// Where a Server checks a pull request out to work on.
pub const GIT_CHECKOUT_PR_PATH: &str = "/v1/git/checkout-pr";
/// Where a Server answers which of its Sessions link each pull request.
pub const PULL_REQUEST_LINKED_SESSIONS_PATH: &str = "/v1/pull-requests/linked-sessions";
/// Where a Server reads many pull requests' statuses at once.
pub const PULL_REQUEST_STATUSES_PATH: &str = "/v1/pull-requests/statuses";
/// Where a Server reads one pull request, as a Sidekick reads a Remote's.
pub const PULL_REQUEST_READ_PATH: &str = "/v1/pull-requests/read";
/// Where a Server lists a repository's pull requests.
pub const PULL_REQUEST_LIST_PATH: &str = "/v1/pull-requests/list";
/// Where a Server reads the logs of a pull request's checks.
pub const PULL_REQUEST_CI_LOGS_PATH: &str = "/v1/pull-requests/ci-logs";

/// Where a Session is made to watch a pull request, and to watch it no more.
pub const SESSION_PULL_REQUEST_WATCH_PATH: &str = "/v1/sessions/{session_id}/pull-requests/watch";

/// The most of a pull request's body the first Turn of a Session begun to
/// work on it carries.
pub const PULL_REQUEST_CONTEXT_BODY_BYTES: usize = 8 * 1024;

/// Whether a pull request is open, closed unmerged, or merged.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
    /// A state this build does not know, from a side newer than it, or one
    /// its Forge named that Shaman does not.
    #[serde(other)]
    Unknown,
}

/// How a pull request's head commit's checks stand, all together.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestChecksState {
    /// No check runs on the head commit.
    None,
    Pending,
    Success,
    Failure,
    /// A state this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What review a pull request's reviewers have decided on, where its
/// repository asks for review.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestReviewDecision {
    /// No review is required, or none is decided.
    None,
    ReviewRequired,
    ChangesRequested,
    Approved,
    /// A decision this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Whether a pull request merges cleanly into its base.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestMergeability {
    Mergeable,
    Conflicting,
    /// The Forge has not worked it out yet.
    Computing,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// What made a Session link a pull request: always something done, never a
/// branch merely seen.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestLinkSource {
    /// A user prompt named it (ADR-0127).
    Referenced,
    /// A person linked it.
    Manual,
    /// The Session created it.
    Created,
    /// The Session was begun to work on it, checked out.
    Checkout,
    /// The Session's Agent linked it.
    Agent,
    /// A source this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl PullRequestLinkSource {
    /// The word a source is stored and spelled as.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Referenced => "referenced",
            Self::Manual => "manual",
            Self::Created => "created",
            Self::Checkout => "checkout",
            Self::Agent => "agent",
            Self::Unknown => "unknown",
        }
    }
}

/// How long a pull request Watch holds its Session Monitoring (ADR-0111).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestWatchUntil {
    /// Until every check of its head commit has finished.
    #[default]
    Checks,
    /// Until the pull request is merged or closed.
    Merged,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// The Watch following a pull request a Session links (ADR-0111): polled by
/// the Server itself, whatever Provider runs, and waking the Session's Agent
/// on what becomes of it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestWatchSummary {
    pub until: PullRequestWatchUntil,
    /// Whether it holds its Session Monitoring now, rather than following
    /// the pull request quietly.
    pub holding: bool,
    /// Whether checks of the head commit still run; none until they have
    /// been read since the Watch started or the branch was last pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_pending: Option<bool>,
    pub started_at: SessionTimestamp,
    /// Since when it has held its Session Monitoring, where it holds it now: a
    /// push begins it again. None from a Server that does not say (added at
    /// protocol 145).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holding_since: Option<SessionTimestamp>,
    /// When the Forge last answered for it. What moves nothing else is told
    /// only every few minutes, so it may have been asked since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<SessionTimestamp>,
}

/// One pull request, by where it is: its Forge, its Forge Host, its
/// repository as `owner/name`, and its number there.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestRef {
    pub forge: ForgeKind,
    /// The Forge Host's name, as `github.com`.
    pub host: String,
    /// `owner/name`.
    pub repository: String,
    pub number: u64,
}

impl PullRequestRef {
    /// The pull request as it is told apart from every other: its host and
    /// repository lower-cased, as a Forge reads them. `None` where its host
    /// is no bare host name or its repository is not `owner/name`.
    pub fn normalized(&self) -> Option<Self> {
        let host = forge_host_name(&self.host)?;
        let repository = self.repository.trim().to_ascii_lowercase();
        let (owner, name) = repository.split_once('/')?;
        let part = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        };
        if !part(owner) || !part(name) || self.number == 0 {
            return None;
        }
        Some(Self {
            forge: self.forge,
            host,
            repository,
            number: self.number,
        })
    }

    /// The pull request's page on its Forge Host.
    pub fn page(&self) -> String {
        format!(
            "https://{}/{}/pull/{}",
            self.host, self.repository, self.number
        )
    }

    /// The pull request whose page `url` is, or is beneath: `https://`
    /// host `/owner/name/pull/123`.
    pub fn of_page(url: &str) -> Option<Self> {
        let (scheme, rest) = url.trim().split_once("://")?;
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        let mut parts = rest.split(['?', '#']).next()?.split('/');
        let host = parts.next()?.to_owned();
        let repository = format!("{}/{}", parts.next()?, parts.next()?);
        let number = parts
            .next()
            .filter(|kind| *kind == "pull")
            .and_then(|_| parts.next())
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))?
            .parse()
            .ok()?;
        Self {
            forge: ForgeKind::GitHub,
            host,
            repository,
            number,
        }
        .normalized()
    }

    /// Whether `other` names the same pull request, case aside.
    pub fn same_as(&self, other: &Self) -> bool {
        self.normalized().is_some() && self.normalized() == other.normalized()
    }
}

/// What was last read of a pull request: enough to show it beside a Session
/// without asking its Forge again.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestSnapshot {
    pub state: PullRequestState,
    #[serde(default)]
    pub is_draft: bool,
    pub title: String,
    pub head_branch: String,
    pub base_branch: String,
    /// Its author's login, where the Forge says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub checks_state: PullRequestChecksState,
    pub review_decision: PullRequestReviewDecision,
    pub mergeability: PullRequestMergeability,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
    /// When the Forge last changed it.
    pub updated_at: SessionTimestamp,
    /// When this Server last read it.
    pub synced_at: SessionTimestamp,
}

impl PullRequestSnapshot {
    /// Whether `other` says anything of the pull request this does not, when
    /// each was read aside.
    pub fn differs_from(&self, other: &Self) -> bool {
        let unsynced = |snapshot: &Self| Self {
            synced_at: SessionTimestamp(0),
            ..snapshot.clone()
        };
        unsynced(self) != unsynced(other)
    }
}

/// A pull request a Session links (a Pull Request Link): which, why, since
/// when, and what was last read of it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionPullRequestLink {
    pub pull_request: PullRequestRef,
    /// Its page on its Forge, where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub source: PullRequestLinkSource,
    pub linked_at: SessionTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<PullRequestSnapshot>,
    /// The Watch following it, where one does: this Server's to say, and
    /// passed over where a Client sends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<PullRequestWatchSummary>,
}

/// The pull request a branch has, as its Forge last said.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BranchPullRequest {
    pub pull_request: PullRequestRef,
    pub url: String,
    /// The commit its head stood at.
    pub head_sha: String,
    pub snapshot: PullRequestSnapshot,
}

/// Which pull request a Repository's branch has, as this Server last read
/// it of the Forge: the latest open one, or else the latest merged or closed,
/// or none. Kept in memory alone, and pushed to every Client as it changes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BranchPullRequestStatus {
    pub repository_id: RepositoryId,
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<BranchPullRequest>,
    /// When the Forge was last asked.
    pub checked_at: SessionTimestamp,
    /// Why the last asking failed, where it did: what is said of the pull
    /// request is then the last good answer, or none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "readable_forge_error"
    )]
    pub problem: Option<Box<ForgeErrorKind>>,
}

/// How a file of a working tree changed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum WorkingTreeChange {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    /// A file became a symbolic link or a submodule, or the other way.
    TypeChanged,
    /// Left in conflict by a merge.
    Unmerged,
    /// A change this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// One changed file of a working tree, by its path from the Worktree's
/// root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkingTreeFile {
    pub path: String,
    pub change: WorkingTreeChange,
}

/// What `POST /v1/git/working-tree-status` is asked: a directory in a
/// Worktree.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkingTreeStatusRequest {
    pub directory: PathBuf,
}

/// The most branches a [`WorkingTreeStatus`] names to merge into.
pub const BASE_BRANCHES_LISTED: usize = 50;

/// A Worktree's status as its branch's actions are offered from: what is
/// changed, staged and untracked, how its branch stands against its upstream
/// and its default branch, and the pull request it has, as last read.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkingTreeStatus {
    pub repository_id: RepositoryId,
    /// The branch checked out, or none where `HEAD` is detached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The commit `HEAD` stands at, or none in a Repository with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub staged: Vec<WorkingTreeFile>,
    #[serde(default)]
    pub unstaged: Vec<WorkingTreeFile>,
    #[serde(default)]
    pub untracked: Vec<String>,
    pub is_default_branch: bool,
    pub has_upstream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_ref: Option<String>,
    #[serde(default)]
    pub ahead_count: u64,
    #[serde(default)]
    pub behind_count: u64,
    /// How many commits the branch has that its default branch does not:
    /// none once its pull request was merged from the very commit it stands
    /// at, as `shipped_by_merged_pr` says.
    #[serde(default)]
    pub ahead_of_default_count: u64,
    /// The default branch it is counted against, as `origin/main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_base_branch: Option<String>,
    /// Whether its pull request was merged into the default branch from the
    /// commit the branch stands at.
    #[serde(default)]
    pub shipped_by_merged_pr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<BranchPullRequestStatus>,
    /// Where a push of the branch checked out goes, and one of a branch made
    /// here anew: none where it goes nowhere, and from a Server that does not
    /// say (added at protocol 145).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_target: Option<PushTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_branch_push_target: Option<PushTarget>,
    /// The branches a pull request from here may merge into, by the name each
    /// has in its own repository, as they were last heard of and no more than
    /// [`BASE_BRANCHES_LISTED`]: to be offered, not to be held to. None from a
    /// Server that does not say (added at protocol 145).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_branches: Vec<String>,
}

/// Where a push goes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PushTarget {
    /// The remote's name, or its URL without any credential.
    pub remote: String,
    /// The branch there; none of one not made yet, which keeps its own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The repository there, as `owner/name`, and its Forge Host, where it is
    /// on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// What `POST /v1/git/branch-pr-status` is asked: the branch a directory's
/// Worktree has checked out, or `branch` of its Repository, and whether to
/// wait on the Forge where what was last read of it has fallen due — a
/// minute after for an open pull request, five for none or a settled one,
/// longer while the Forge fails. What has not fallen due is answered as it
/// was read either way; without `refresh`, what has is answered so too, and
/// read again behind the answer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BranchPullRequestStatusRequest {
    pub directory: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub refresh: bool,
}

/// What `POST /v1/git/resolve-pr` is asked: what a person wrote of a pull
/// request — its URL, `#123`, `123`, `owner/repo#123`, or
/// `gh pr checkout 123` — read against the Repository a directory is in.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolvePullRequestRequest {
    pub directory: PathBuf,
    pub reference: String,
}

/// A pull request resolved against a Repository: which it is, as its Forge
/// says now, and the remote of the Repository it was found through.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolvedPullRequest {
    pub pull_request: PullRequestRef,
    pub url: String,
    pub snapshot: PullRequestSnapshot,
    pub head_sha: String,
    /// The repository its head branch is in, as `owner/name`, where it still
    /// is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_repository: Option<String>,
    /// Whether its head is in another repository than its base: a fork's.
    #[serde(default)]
    pub is_cross_repository: bool,
    /// Whether the base repository's maintainers may push to its head.
    #[serde(default)]
    pub maintainer_can_modify: bool,
    /// The remote of the Repository naming its base repository, where one
    /// does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_remote: Option<String>,
    /// Its description, cut to [`PULL_REQUEST_CONTEXT_BODY_BYTES`].
    #[serde(default)]
    pub body: String,
}

/// Where a pull request is checked out to be worked on.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestCheckoutMode {
    /// In the Worktree the directory is in, switching its branch.
    Local,
    /// In a Managed Worktree of its own.
    Worktree,
}

/// What `POST /v1/git/checkout-pr` is asked: the pull request a person
/// wrote, read as `POST /v1/git/resolve-pr` reads it, checked out as `mode`
/// says.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutPullRequestRequest {
    pub directory: PathBuf,
    pub reference: String,
    pub mode: PullRequestCheckoutMode,
}

/// A pull request checked out: where to begin a Session on it, the branch
/// it is on, whether that branch stands at the pull request's head, and the
/// link that Session is to be begun with.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestCheckout {
    pub pull_request: ResolvedPullRequest,
    pub execution_directory: ExecutionDirectory,
    pub branch: String,
    /// Whether the branch stands at the pull request's head: not where local
    /// changes or commits kept a reused Worktree from moving to it.
    pub is_on_pr_head: bool,
    /// Whether a Worktree that had the branch already was reused.
    #[serde(default)]
    pub reused_worktree: bool,
    /// Whether what is pushed from the branch, as it is configured, goes to
    /// the pull request's head: not for a fork whose maintainers may not push
    /// to it, nor from a branch that was here already and tracks another.
    #[serde(default)]
    pub pushable: bool,
    /// The link to begin a Session on it with, as `CreateSessionRequest`
    /// carries it.
    pub link: SessionPullRequestLink,
    /// The Prompt to begin that Session with where the person writes none.
    pub suggested_prompt: String,
}

/// What `POST /v1/sessions/{session_id}/pull-requests` is asked: a pull
/// request for the Session to link, and why.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LinkPullRequestRequest {
    pub pull_request: PullRequestRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub source: PullRequestLinkSource,
}

/// What `DELETE /v1/sessions/{session_id}/pull-requests` is asked: the pull
/// request the Session is to link no more.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnlinkPullRequestRequest {
    pub pull_request: PullRequestRef,
}

/// What `PUT /v1/sessions/{session_id}/pull-requests/watch` is asked: a pull
/// request for the Session to watch, linked first where it is not, and until
/// when that holds the Session Monitoring. Asked of one it watches already, it
/// changes `until` alone, and nothing where that goes unsaid.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WatchPullRequestRequest {
    pub pull_request: PullRequestRef,
    /// Until its checks have finished, where a Watch starts with this unsaid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<PullRequestWatchUntil>,
}

/// What watching a pull request came to: the Session's Pull Request Links as
/// it leaves them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WatchPullRequestAnswer {
    pub linked_pull_requests: Vec<SessionPullRequestLink>,
    /// How the pull request had ended already, where it had: there was
    /// nothing left to watch, so no Watch started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_ended_state: Option<PullRequestState>,
}

/// What `DELETE /v1/sessions/{session_id}/pull-requests/watch` is asked: the
/// pull request the Session is to watch no more, linked still.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnwatchPullRequestRequest {
    pub pull_request: PullRequestRef,
}

/// A Session's Pull Request Links, as linking or unlinking one leaves them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionPullRequestLinks {
    pub linked_pull_requests: Vec<SessionPullRequestLink>,
}

/// What `POST /v1/pull-requests/linked-sessions` is asked: pull requests,
/// each to be answered with the Sessions linking it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestLinkedSessionsRequest {
    pub pull_requests: Vec<PullRequestRef>,
}

/// One pull request and the Sessions linking it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestLinkedSessions {
    pub pull_request: PullRequestRef,
    pub session_ids: Vec<SessionId>,
}

/// What `POST /v1/pull-requests/linked-sessions` answers, one entry for each
/// pull request asked of, in order.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestLinkedSessionsAnswer {
    pub pull_requests: Vec<PullRequestLinkedSessions>,
}

/// How one check of a pull request's head commit stands.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestCheckState {
    Pending,
    Success,
    Failure,
    /// Held until somebody who may approves its running.
    ActionRequired,
    Cancelled,
    Skipped,
    Neutral,
    /// A state this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// One check of a pull request's head commit, by the name its Forge lists it
/// under.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestCheck {
    pub name: String,
    pub state: PullRequestCheckState,
    /// Its own page, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Whether it must pass before the pull request merges, where its Forge
    /// says.
    #[serde(default)]
    pub required: bool,
}

/// What `POST /v1/pull-requests/statuses` is asked: pull requests to read
/// together.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestStatusesRequest {
    pub pull_requests: Vec<PullRequestRef>,
    /// Whether to list each one's checks by name (added at protocol 145). It
    /// costs a read of each, so a Server lists them of so many alone, and
    /// answers the rest with none.
    #[serde(default)]
    pub include_checks: bool,
}

/// One pull request's status as `POST /v1/pull-requests/statuses` read it,
/// or why it could not.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestStatus {
    pub pull_request: PullRequestRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<PullRequestSnapshot>,
    /// Its head commit's checks, where they were asked for and read: none
    /// from a Server that does not list them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<PullRequestCheck>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "readable_forge_error"
    )]
    pub problem: Option<Box<ForgeErrorKind>>,
}

/// What `POST /v1/pull-requests/statuses` answers, one entry for each pull
/// request asked of, in order.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestStatuses {
    pub statuses: Vec<PullRequestStatus>,
}

/// Which pull request is asked of, or which repository's: by its URL; or by
/// its number in `repository`, as `owner/name`, on `host`, each read of the
/// Workspace `workspace_id` names where it goes unsaid — the repository its
/// `upstream` remote names, or else its `origin`'s.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<WorkspaceId>,
}

/// A part of a pull request read only where it is asked for.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestSection {
    /// Its description.
    Body,
    /// Each check of its head commit.
    Checks,
    /// Its reviews' threads, unresolved alone unless asked otherwise.
    Threads,
    /// Its comments, and what its reviews say of themselves.
    Comments,
    Diff,
    /// A part this build does not know, from a side newer than it, which
    /// reads as none.
    #[serde(other)]
    Unknown,
}

/// What `POST /v1/pull-requests/read` is asked: a pull request, how it
/// stands, and the parts of it named — or, by `cursor`, what followed where
/// an earlier answer ended, of the part that ended there alone.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReadPullRequestRequest {
    pub target: PullRequestTarget,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<PullRequestSection>,
    /// Whether resolved threads are read too.
    #[serde(default)]
    pub include_resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// How many of a pull request's checks stand each way.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestCheckCounts {
    pub passed: u64,
    pub pending: u64,
    pub failed: u64,
    /// Whether some could not be read, so there may be more than these.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

/// Something somebody wrote on a pull request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestRemark {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub body: String,
    /// Whether `body` was cut short.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub created_at: SessionTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What a review decided, in its Forge's word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_state: Option<String>,
}

/// A thread of a review: where it stands in the change, and what was said.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestThread {
    /// What replying to it or resolving it names it by.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default)]
    pub resolved: bool,
    /// Whether the lines it is on have changed since.
    #[serde(default)]
    pub outdated: bool,
    pub comments: Vec<PullRequestRemark>,
    /// Whether more was said in it than `comments` holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Text of a pull request, as much of it as is told.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestText {
    pub text: String,
    /// Whether there is more of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// What `POST /v1/pull-requests/read` answers: how the pull request stands,
/// and each part of it that was asked for. Everything its Forge's users
/// wrote is held to what a reader can see, with no credential in it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestReading {
    pub pull_request: PullRequestRef,
    pub url: String,
    pub head_sha: String,
    pub snapshot: PullRequestSnapshot,
    /// How many commits its base has that its head does not, where the Forge
    /// said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind_by: Option<u64>,
    /// Whether its Forge merges it by itself once it may be.
    #[serde(default)]
    pub auto_merge_enabled: bool,
    #[serde(default)]
    pub checks: PullRequestCheckCounts,
    #[serde(default)]
    pub unresolved_threads: u64,
    /// Whether there are more threads than were counted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unresolved_threads_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<PullRequestText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_runs: Option<Vec<PullRequestCheck>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<Vec<PullRequestThread>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<Vec<PullRequestRemark>>,
    /// What reads the threads and comments after these, where there are any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<PullRequestText>,
    /// What reads the rest of the diff, where there is more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_cursor: Option<String>,
}

/// Which pull requests a listing reads.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PullRequestListState {
    #[default]
    Open,
    /// Closed without being merged.
    Closed,
    Merged,
    All,
    /// A choice this build does not know, from a side newer than it, which
    /// reads as every one.
    #[serde(other)]
    Unknown,
}

/// What `POST /v1/pull-requests/list` is asked: the pull requests of the
/// repository `target` names, its number and any pull request its URL names
/// passed over, those most lately changed first.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestListRequest {
    pub target: PullRequestTarget,
    #[serde(default)]
    pub state: PullRequestListState,
    /// Words to find, searched as words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Those opened by this login, or by the viewer where it is `@me`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Those whose head is this branch, and those to merge into this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One pull request as a listing read it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ListedPullRequest {
    pub pull_request: PullRequestRef,
    pub url: String,
    pub snapshot: PullRequestSnapshot,
}

/// What `POST /v1/pull-requests/list` answers.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestListing {
    pub host: String,
    pub repository: String,
    pub pull_requests: Vec<ListedPullRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// What `POST /v1/pull-requests/ci-logs` is asked: the logs of the check
/// named, or of those that failed, each its last `tail_lines` lines.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestCiLogsRequest {
    pub target: PullRequestTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_lines: Option<u32>,
}

/// What one check's log ends with.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestCiLog {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Its log, or what the check reported of itself where it has none;
    /// none where neither could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Whether there is more of it, before what is here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// What its reader should know of the log, or why there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What `POST /v1/pull-requests/ci-logs` answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullRequestCiLogs {
    pub pull_request: PullRequestRef,
    pub url: String,
    pub head_sha: String,
    pub checks: Vec<PullRequestCiLog>,
    /// How many more checks failed than are here.
    #[serde(default)]
    pub omitted: u64,
}

/// A Session's Pull Request Links as they stand now, carried to a client
/// that may be listing that Session without having it open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionLinkedPullRequestsChanged {
    pub session_id: SessionId,
    pub linked_pull_requests: Vec<SessionPullRequestLink>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_is_read_of_its_page_and_of_no_other() {
        let read = PullRequestRef::of_page("https://GitHub.com/Acme/Widgets/pull/131/files?w=1")
            .expect("a pull request's page");
        assert_eq!(read.page(), "https://github.com/acme/widgets/pull/131");
        for other in [
            "",
            "#131",
            "file://github.com/acme/widgets/pull/131",
            "https://github.com/acme/widgets/issues/131",
            "https://github.com/acme/widgets/pull/+1",
            "https://github.com/acme/widgets/pull/0",
            "https://github.com/acme/pull/131",
        ] {
            assert_eq!(PullRequestRef::of_page(other), None, "{other}");
        }
    }

    #[test]
    fn every_pull_request_kind_reads_one_it_does_not_know_as_unknown() {
        assert_eq!(
            serde_json::from_str::<PullRequestState>("\"queued\"").unwrap(),
            PullRequestState::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestChecksState>("\"skipped\"").unwrap(),
            PullRequestChecksState::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestReviewDecision>("\"dismissed\"").unwrap(),
            PullRequestReviewDecision::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestMergeability>("\"blocked\"").unwrap(),
            PullRequestMergeability::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestLinkSource>("\"watch\"").unwrap(),
            PullRequestLinkSource::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestWatchUntil>("\"approved\"").unwrap(),
            PullRequestWatchUntil::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestSection>("\"commits\"").unwrap(),
            PullRequestSection::Unknown
        );
        assert_eq!(
            serde_json::from_str::<PullRequestListState>("\"draft\"").unwrap(),
            PullRequestListState::Unknown
        );
        assert_eq!(
            serde_json::from_str::<WorkingTreeChange>("\"ignored\"").unwrap(),
            WorkingTreeChange::Unknown
        );
        assert_eq!(
            serde_json::to_string(&PullRequestReviewDecision::ChangesRequested).unwrap(),
            "\"changes_requested\""
        );
    }

    #[test]
    fn a_pull_request_is_told_apart_case_aside() {
        let named = |host: &str, repository: &str, number| PullRequestRef {
            forge: ForgeKind::GitHub,
            host: host.into(),
            repository: repository.into(),
            number,
        };
        assert_eq!(
            named(" GitHub.com", "Octo/Hello-World", 7).normalized(),
            Some(named("github.com", "octo/hello-world", 7))
        );
        assert!(named("github.com", "Octo/Repo", 7).same_as(&named("GITHUB.COM", "octo/repo", 7)));
        assert!(!named("github.com", "octo/repo", 7).same_as(&named("github.com", "octo/repo", 8)));
        for (host, repository, number) in [
            ("github.com", "octo", 1),
            ("github.com", "octo/", 1),
            ("github.com", "o/r/x", 1),
            ("https://github.com", "o/r", 1),
            ("github.com", "o/r", 0),
        ] {
            assert_eq!(named(host, repository, number).normalized(), None);
        }
    }
}
