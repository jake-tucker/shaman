//! The routes a Server answers of pull requests (ADR-0109): a Worktree's
//! status and the pull request its branch has, a pull request resolved from
//! what a person wrote and checked out to work on, the Pull Request Links a
//! Session carries, and many pull requests' statuses read together. All of
//! them are its Session API, which a Peer may ask over a Pairing as its own
//! Client does.
//!
//! Which pull request a branch has is kept in memory alone, read of the
//! Forge as it falls due — on the background tier where no one waits on it —
//! and again whenever the branch of a Worktree someone looked at lately
//! moves. A Session links a pull request only for something done: a person
//! or its Agent linking it, or the Session being begun on it checked out;
//! never for a branch merely seen.

use crate::protocol::{SESSION_WATCHES_PATH, SessionWatches, StopServerWatchRequest};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use axum::{
    Json,
    extract::{Path as AxumPath, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt as _, stream};

use super::{
    AppState, decode_session_command, forge::forge_error_response, session_error_response,
};
use crate::{
    forge::{
        BatchPolicy, BranchKey, BranchStatuses, Forge, ForgeError, ForgeHost, OpenedPullRequest,
        Priority, PullRequestDetail, PullRequestToOpen,
        hygiene::{clean_block, clean_line},
        parse_pull_request_reference,
    },
    protocol::{
        BranchPullRequest, BranchPullRequestStatus, BranchPullRequestStatusRequest,
        CheckoutAssociation, CheckoutId, CheckoutKind, CheckoutPullRequestRequest,
        CheckoutRevision, ExecutionDirectory, ForgeErrorKind, ForgeKind, GIT_BRANCH_PR_STATUS_PATH,
        GIT_CHECKOUT_PR_PATH, GIT_RESOLVE_PR_PATH, GIT_WORKING_TREE_STATUS_PATH, GitActionError,
        GitActionErrorKind, LinkPullRequestRequest, PULL_REQUEST_CI_LOGS_PATH,
        PULL_REQUEST_LINKED_SESSIONS_PATH, PULL_REQUEST_LIST_PATH, PULL_REQUEST_READ_PATH,
        PULL_REQUEST_STATUSES_PATH, PullRequestCheckout, PullRequestCheckoutMode,
        PullRequestChecksState, PullRequestLinkSource, PullRequestLinkedSessions,
        PullRequestLinkedSessionsAnswer, PullRequestLinkedSessionsRequest, PullRequestRef,
        PullRequestState, PullRequestStatus, PullRequestStatuses, PullRequestStatusesRequest,
        PullRequestWatchUntil, PushTarget, Repository, RepositoryId, ResolvePullRequestRequest,
        ResolvedPullRequest, SESSION_PULL_REQUEST_WATCH_PATH, SessionErrorCode, SessionId,
        SessionPullRequestLink, SessionPullRequestLinks, SourceControlAvailability,
        UnlinkPullRequestRequest, UnwatchPullRequestRequest, WatchPullRequestAnswer,
        WatchPullRequestRequest, WorkingTreeStatus, WorkingTreeStatusRequest,
    },
    sessions::{
        CheckoutMove, HoldsNoLinks, PastCeiling, PullRequestLinkError, SessionStore, WatchRefused,
    },
    source_control::{
        BranchStanding, LocalWorkingTreeStatus, PullRequestCheckoutPlace, PullRequestCheckoutPlan,
        PullRequestCheckoutRefusal, PullRequestPush, PushRoute, SourceControlService, naming,
        sibling_repository_url, without_credentials,
    },
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .post(GIT_WORKING_TREE_STATUS_PATH, working_tree_status)
        .post(GIT_BRANCH_PR_STATUS_PATH, branch_pull_request_status)
        .post(GIT_RESOLVE_PR_PATH, resolve_pull_request)
        .post(GIT_CHECKOUT_PR_PATH, checkout_pull_request)
        .post(PULL_REQUEST_LINKED_SESSIONS_PATH, linked_sessions)
        .post(PULL_REQUEST_STATUSES_PATH, pull_request_statuses)
        .post(
            PULL_REQUEST_READ_PATH,
            super::pull_request_tools::read_route,
        )
        .post(
            PULL_REQUEST_LIST_PATH,
            super::pull_request_tools::list_route,
        )
        .post(
            PULL_REQUEST_CI_LOGS_PATH,
            super::pull_request_tools::ci_logs_route,
        )
        .post(
            crate::protocol::WORKFLOW_READ_PATH,
            super::workflow_tools::read_route,
        )
}

/// The routes of one Session's Pull Request Links, which join the Session
/// routes that hydrate the Session they name first.
pub(super) fn session_routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .post("/v1/sessions/{session_id}/pull-requests", link_pull_request)
        .delete(
            "/v1/sessions/{session_id}/pull-requests",
            unlink_pull_request,
        )
        .get(SESSION_WATCHES_PATH, server_watches)
        .put(SESSION_WATCHES_PATH, watch_workflow)
        .delete(SESSION_WATCHES_PATH, stop_server_watch)
        .put(SESSION_PULL_REQUEST_WATCH_PATH, watch_pull_request)
        .delete(SESSION_PULL_REQUEST_WATCH_PATH, unwatch_pull_request)
}

/// The most pull requests one request has the checks of listed by name: those
/// past it are answered with how they stand alone.
const CHECKS_LISTED: usize = 20;
/// How many of them are read at a time, so that one request never spends a
/// host's quota in one go.
const CHECKS_AT_ONCE: usize = 4;

/// A remote of a Repository naming a repository on a Forge Host.
#[derive(Clone, Debug)]
pub(super) struct ForgeRemote {
    name: String,
    url: String,
    pub(super) host: ForgeHost,
    pub(super) repository: String,
}

impl ForgeRemote {
    fn names(&self, host: &ForgeHost, repository: &str) -> bool {
        self.host == *host && self.repository.eq_ignore_ascii_case(repository)
    }

    fn owner(&self) -> &str {
        self.repository
            .split_once('/')
            .map_or(self.repository.as_str(), |(owner, _)| owner)
    }
}

/// Why something asked of pull requests was not done.
#[derive(Debug)]
pub(super) enum Failure {
    /// What was asked cannot be read as asked.
    Invalid(String),
    /// The directory is in no Repository this can be done in.
    Workspace(String),
    /// The pull request was not checked out, as this says.
    Refused(String),
    /// A Session works in the Worktree to be switched, as this says.
    Working(String),
    Forge(ForgeError),
}

impl Failure {
    /// Why, in words alone, which anybody may be told: Git's own among them
    /// repeat what a host sent it, and the URL it was reached at.
    pub(super) fn words(self) -> String {
        match self {
            Self::Invalid(why) | Self::Workspace(why) | Self::Refused(why) | Self::Working(why) => {
                clean_block(&why)
            }
            Self::Forge(error) => error.message,
        }
    }

    fn response(self, state: &AppState) -> Response {
        let (status, code) = match &self {
            Self::Invalid(_) => (StatusCode::BAD_REQUEST, SessionErrorCode::InvalidCommand),
            Self::Workspace(_) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                SessionErrorCode::InvalidWorkspace,
            ),
            Self::Refused(_) => (
                StatusCode::CONFLICT,
                SessionErrorCode::PullRequestCheckoutRefused,
            ),
            Self::Working(_) => (StatusCode::CONFLICT, SessionErrorCode::WorkingSession),
            Self::Forge(error) => return forge_error_response(state, error),
        };
        session_error_response(status, code, self.words())
    }
}

impl From<PullRequestCheckoutRefusal> for Failure {
    fn from(refusal: PullRequestCheckoutRefusal) -> Self {
        match refusal {
            PullRequestCheckoutRefusal::Failed(why) => Self::Workspace(why),
            PullRequestCheckoutRefusal::Working => Self::Working(refusal.to_string()),
            refusal => Self::Refused(refusal.to_string()),
        }
    }
}

/// Why a Session was not made to watch a pull request.
#[derive(Debug)]
pub(crate) enum WatchRefusal {
    Link(PullRequestLinkError),
    Forge(ForgeError),
    /// The Peer asking is held to a ceiling the Session works past.
    PastCeiling(PastCeiling),
}

impl From<WatchRefused> for WatchRefusal {
    fn from(refused: WatchRefused) -> Self {
        match refused {
            WatchRefused::Link(error) => Self::Link(error),
            WatchRefused::PastCeiling(past) => Self::PastCeiling(past),
        }
    }
}

impl From<PullRequestLinkError> for WatchRefusal {
    fn from(error: PullRequestLinkError) -> Self {
        Self::Link(error)
    }
}

/// `status`, the local status of a Worktree of `repository_id`, beside what
/// was last read of its branch's pull request: its commits counted against
/// the default branch as none where that pull request was merged into the
/// default branch from the very commit it stands at.
fn working_tree_status_of(
    repository_id: RepositoryId,
    status: LocalWorkingTreeStatus,
    pull_request: Option<BranchPullRequestStatus>,
) -> WorkingTreeStatus {
    let default_short = status
        .default_base_branch
        .as_deref()
        .map(|default| default.split_once('/').map_or(default, |(_, short)| short));
    let shipped_by_merged_pr = pull_request
        .as_ref()
        .and_then(|status| status.pull_request.as_ref())
        .is_some_and(|merged| {
            merged.snapshot.state == PullRequestState::Merged
                && Some(merged.snapshot.base_branch.as_str()) == default_short
                && status.head_sha.as_deref() == Some(merged.head_sha.as_str())
        });
    WorkingTreeStatus {
        repository_id,
        branch: status.branch,
        head_sha: status.head_sha,
        staged: status.staged,
        unstaged: status.unstaged,
        untracked: status.untracked,
        is_default_branch: status.is_default_branch,
        has_upstream: status.upstream_ref.is_some(),
        upstream_ref: status.upstream_ref,
        ahead_count: status.ahead_count,
        behind_count: status.behind_count,
        ahead_of_default_count: if shipped_by_merged_pr {
            0
        } else {
            status.ahead_of_default_count
        },
        default_base_branch: status.default_base_branch,
        shipped_by_merged_pr,
        pull_request,
        push_target: None,
        new_branch_push_target: None,
        base_branches: status.base_branches,
    }
}

/// What a read of a pull request says of it, as a branch's status carries
/// it.
pub(super) fn branch_pull_request(detail: &PullRequestDetail) -> BranchPullRequest {
    BranchPullRequest {
        pull_request: detail.pull_request.clone(),
        url: detail.url.clone(),
        head_sha: detail.head_sha.clone(),
        snapshot: detail.snapshot.clone(),
    }
}

/// `url`, a remote's URL with any credential put out of sight, with no user
/// information at all: what a URL-valued push remote is configured as.
fn without_user(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('@') {
            Some((user, rest)) if !user.contains('/') => format!("{scheme}://{rest}"),
            _ => url.to_owned(),
        },
        None => url.to_owned(),
    }
}

/// Whether `error`, asking one of a Repository's remotes, says only that the
/// next is the one to ask: it has no such thing, or is a host no credential
/// speaks for.
fn looks_further(error: &ForgeError) -> bool {
    matches!(
        error.kind,
        ForgeErrorKind::NotFound | ForgeErrorKind::NotConfigured
    )
}

/// `mutex`, locked, whatever a panic elsewhere left it holding.
fn held<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The pull requests a Server reads and checks out, and which each branch
/// has.
#[derive(Clone)]
pub(crate) struct PullRequests {
    pub(super) forge: Forge,
    pub(super) source_control: SourceControlService,
    pub(super) sessions: SessionStore,
    pub(super) branches: BranchStatuses,
    /// Held by whoever reads each branch for its status, so one who comes as
    /// it is read waits for what that finds rather than reading it as well.
    reading: Arc<Mutex<HashMap<BranchKey, Arc<tokio::sync::Mutex<()>>>>>,
    /// The commit each branch stood at as its pull request was last read, so
    /// it is read again only where the branch moved since.
    read_at: Arc<Mutex<HashMap<BranchKey, String>>>,
    /// How many pull requests this Server has opened of each branch, so a
    /// read that began before one, and found none, is not believed after it.
    opened: Arc<Mutex<HashMap<BranchKey, u64>>>,
}

/// A branch a stacked git action has just pushed.
#[derive(Clone, Copy, Debug)]
pub(super) struct PushedBranch<'a> {
    pub(super) repository: &'a RepositoryId,
    /// The Worktree it was pushed from.
    pub(super) root: &'a Path,
    pub(super) branch: &'a str,
    /// Where it went.
    pub(super) route: &'a PushRoute,
    /// The commit it was pushed at.
    pub(super) head: &'a str,
    /// Whether it stood there already, so that nothing moved.
    pub(super) up_to_date: bool,
}

/// A pull request to open of a branch just pushed.
#[derive(Clone, Copy, Debug)]
pub(super) struct NewPullRequest<'a> {
    pub(super) repository: &'a RepositoryId,
    pub(super) root: &'a Path,
    pub(super) branch: &'a str,
    pub(super) route: &'a PushRoute,
    pub(super) base: &'a str,
    pub(super) title: &'a str,
    pub(super) body: &'a str,
    pub(super) draft: bool,
}

/// Why a branch's pull request is to be read again behind whoever asked,
/// which is asked once more as its turn to be read comes: what was read
/// meanwhile may have answered it.
#[derive(Debug)]
enum ReadAgain {
    /// What was last read of it is past the time it is believed for.
    Due,
    /// Its branch stands at the commit `to`, and may have had a pull request
    /// opened where it had none, `perhaps_opened` says.
    Moved { to: String, perhaps_opened: bool },
    /// It was just pushed, which nothing read before then can say anything of.
    Pushed,
}

fn forge_refused(why: String) -> GitActionError {
    GitActionError::new(GitActionErrorKind::ForgeRefused, why)
}

impl PullRequests {
    pub(super) fn new(
        forge: Forge,
        source_control: SourceControlService,
        sessions: SessionStore,
        branches: BranchStatuses,
    ) -> Self {
        Self {
            forge,
            source_control,
            sessions,
            branches,
            reading: Arc::default(),
            read_at: Arc::default(),
            opened: Arc::default(),
        }
    }

    /// Reads a branch's pull request again whenever the branch of a Worktree
    /// someone looked at lately moves — a commit, a switch, a Turn that ended
    /// having moved it, or that may have pushed it and opened its pull
    /// request — for as long as the Server runs.
    pub(super) fn follow_checkout_moves(&self) {
        let mut moves = self.sessions.hear_checkout_moves();
        let this = self.clone();
        tokio::spawn(async move {
            while let Some(moved) = moves.recv().await {
                let (checkout, standing) = match moved {
                    // The reading says where it stands: nothing more is asked
                    // of Git, as a busy Repository's are many.
                    CheckoutMove::Read(reading) => match reading.revision {
                        Some(CheckoutRevision::Branch {
                            name,
                            commit: Some(commit),
                        }) => (
                            reading.association,
                            BranchStanding {
                                branch: Some(name),
                                head_sha: Some(commit),
                                ..BranchStanding::default()
                            },
                        ),
                        _ => continue,
                    },
                    CheckoutMove::TurnSettled(checkout) => {
                        if !this.branches.recently_observed(&checkout.id) {
                            continue;
                        }
                        match this.source_control.branch_standing(&checkout.root).await {
                            Ok(standing) => (checkout, standing),
                            Err(_) => continue,
                        }
                    }
                };
                let (Some(branch), Some(head)) = (&standing.branch, &standing.head_sha) else {
                    continue;
                };
                let key = BranchKey::new(&checkout.repository, branch);
                let wanted = ReadAgain::Moved {
                    to: head.clone(),
                    // Pushed since, perhaps, and its pull request opened,
                    // moving nothing here: a Turn that did so is told of at
                    // its end, not once a branch with none falls due.
                    perhaps_opened: standing.upstream_ref.is_some() && !standing.is_default_branch,
                };
                if this.is_wanted(&key, &wanted) && this.branches.recently_observed(&checkout.id) {
                    this.refresh_behind(checkout.root, key, wanted);
                }
            }
        });
    }

    /// Takes word that a stacked git action has pushed a branch: the one
    /// place whatever waits on a push hears of it as soon as it is done,
    /// rather than at its next look. Which pull request the branch has is read
    /// again behind it, its checks and its head having moved, and whoever
    /// watches a pull request of it waits for the new head's checks from here.
    pub(super) fn branch_pushed(&self, pushed: PushedBranch<'_>) {
        tracing::debug!(
            branch = pushed.branch,
            to = pushed.route.branch,
            head = pushed.head,
            "a branch was pushed"
        );
        if !pushed.up_to_date {
            // A pull request knows its head by the name it has on its host.
            self.sessions
                .branch_pushed(pushed.repository, &pushed.route.branch);
        }
        self.refresh_behind(
            pushed.root.to_owned(),
            BranchKey::new(pushed.repository, pushed.branch),
            ReadAgain::Pushed,
        );
    }

    /// The open pull request the branch checked out at `root` has, as its
    /// Forge says now.
    pub(super) async fn open_pull_request_of(
        &self,
        repository: &RepositoryId,
        root: &Path,
        branch: &str,
        priority: Priority,
    ) -> Result<Option<BranchPullRequest>, GitActionError> {
        let status = self
            .read_branch(root, &BranchKey::new(repository, branch), priority)
            .await
            .map_err(|failure| forge_refused(failure.words()))?;
        if let Some(problem) = status.problem {
            return Err(forge_refused(format!(
                "whether the branch has a pull request could not be read: {}",
                problem.words()
            )));
        }
        Ok(status
            .pull_request
            .filter(|read| read.snapshot.state == PullRequestState::Open))
    }

    /// The repository `remote`, one of `remotes` by its name or else a URL,
    /// is of.
    pub(super) fn repository_meant(
        &self,
        remotes: &[ForgeRemote],
        remote: &str,
    ) -> Option<(ForgeHost, String)> {
        remotes
            .iter()
            .find(|named| named.name == remote)
            .map(|named| (named.host.clone(), named.repository.clone()))
            .or_else(|| self.forge.remote_target(remote))
    }

    /// Opens the pull request `asked` in the repository `upstream` names, or
    /// else `origin`, keeps it as the branch's, and reads it again behind,
    /// once the host has worked out its checks.
    pub(super) async fn open_new_pull_request(
        &self,
        asked: NewPullRequest<'_>,
        priority: Priority,
    ) -> Result<BranchPullRequest, GitActionError> {
        let remotes = self
            .forge_remotes(asked.root)
            .await
            .map_err(|failure| forge_refused(failure.words()))?;
        let base = remotes.first().ok_or_else(|| {
            forge_refused("no remote of the repository names a GitHub repository".to_owned())
        })?;
        let head = self
            .repository_meant(&remotes, &asked.route.remote)
            .filter(|(host, _)| *host == base.host)
            .ok_or_else(|| {
                forge_refused(format!(
                    "the branch was pushed somewhere {} does not hold",
                    base.host.as_str()
                ))
            })?;
        let opened = self
            .forge
            .open_pull_request(
                &base.host,
                &base.repository,
                &PullRequestToOpen {
                    title: asked.title.to_owned(),
                    body: asked.body.to_owned(),
                    base_branch: asked.base.to_owned(),
                    head_repository: head.1,
                    head_branch: asked.route.branch.clone(),
                    draft: asked.draft,
                },
                priority,
            )
            .await
            .map_err(|error| forge_refused(error.message))?;
        let detail = match opened {
            OpenedPullRequest::Opened(detail) => *detail,
            OpenedPullRequest::Refused(why) => {
                return Err(forge_refused(format!(
                    "{} did not open the pull request: {why}",
                    base.host.as_str()
                )));
            }
        };
        let opened = branch_pull_request(&detail);
        let key = BranchKey::new(asked.repository, asked.branch);
        *held(&self.opened).entry(key.clone()).or_default() += 1;
        let keep = move |this: &Self, read: &PullRequestDetail| {
            let (status, changed) = this
                .branches
                .record_read(&key, Some(branch_pull_request(read)));
            if changed {
                this.sessions.publish_branch_pull_request(status);
            }
            this.sessions.record_pull_request_snapshot(
                &read.pull_request,
                Some(&read.url),
                &read.snapshot,
            );
        };
        keep(self, &detail);
        let this = self.clone();
        tokio::spawn(async move {
            // Asked by its number: the host may be a moment finding it by its
            // branch.
            if let Ok(read) = this
                .forge
                .refresh_pull_request(
                    &detail.pull_request,
                    Priority::Background,
                    BatchPolicy::BACKGROUND,
                )
                .await
            {
                keep(&this, &read.into_value());
            }
        });
        Ok(opened)
    }

    /// Whether a Session works in the Worktree of `repository` at `root`.
    fn works_in(&self, repository: &RepositoryId, root: &Path) -> bool {
        let checkout = CheckoutAssociation {
            recovery_revision: None,
            reclaim: None,
            id: CheckoutId::from_root(repository, root),
            repository: repository.clone(),
            root: root.to_owned(),
            kind: CheckoutKind::Linked,
        };
        self.sessions.checkout_activity(&checkout).working != 0
    }

    /// The Repository `directory` is in, and the Worktree.
    pub(super) async fn locate(
        &self,
        directory: &Path,
    ) -> Result<(Repository, Option<CheckoutAssociation>), Failure> {
        let reading = self.source_control.resolve(directory, None).await;
        let Some(repository) = reading.workspace.repository else {
            let directory = directory.display();
            return Err(Failure::Workspace(match reading.workspace.source_control {
                // One Git could not read, or was too slow to, may be.
                SourceControlAvailability::Unavailable { reason } => {
                    format!("Git could not read {directory}: {reason}")
                }
                _ => format!("{directory} is in no Git repository"),
            }));
        };
        Ok((*repository, reading.checkout))
    }

    /// Every remote of the Repository `directory` is in that names a
    /// repository on a Forge Host: `upstream` first, then `origin`, then the
    /// rest by name.
    pub(super) async fn forge_remotes(
        &self,
        directory: &Path,
    ) -> Result<Vec<ForgeRemote>, Failure> {
        let mut remotes = self
            .source_control
            .remotes(directory)
            .await
            .map_err(Failure::Workspace)?
            .into_iter()
            .filter_map(|remote| {
                let (host, repository) = self.forge.remote_target(&remote.url)?;
                Some(ForgeRemote {
                    name: remote.name,
                    url: remote.url,
                    host,
                    repository,
                })
            })
            .collect::<Vec<_>>();
        remotes.sort_by_key(|remote| {
            let rank = match remote.name.as_str() {
                "upstream" => 0,
                "origin" => 1,
                _ => 2,
            };
            (rank, remote.name.clone())
        });
        Ok(remotes)
    }

    /// The remote of the Repository `directory` is in whose repository a pull
    /// request from there is opened in, and that repository's name; none where
    /// none of them is on a Forge Host.
    pub(super) async fn base_remote(&self, directory: &Path) -> Option<(String, String)> {
        let remote = self
            .forge_remotes(directory)
            .await
            .ok()?
            .into_iter()
            .next()?;
        Some((remote.name, remote.repository))
    }

    /// The pull request `reference` names, read against the Repository
    /// `directory` is in: a number alone is looked for in `upstream`'s
    /// repository first, then `origin`'s. Answers what was read of it, the
    /// remote naming its base repository where one does, and the
    /// Repository's remotes.
    async fn resolve(
        &self,
        directory: &Path,
        reference: &str,
    ) -> Result<(PullRequestDetail, Option<ForgeRemote>, Vec<ForgeRemote>), Failure> {
        let parsed = parse_pull_request_reference(reference).ok_or_else(|| {
            Failure::Invalid(format!(
                "{reference:?} names no pull request: write its URL, #123, 123 or \
                 owner/repo#123"
            ))
        })?;
        let remotes = self.forge_remotes(directory).await?;
        let candidates = match (&parsed.host, &parsed.repository) {
            (Some(host), Some(repository)) => ForgeHost::parse(host)
                .map(|host| vec![(host, repository.clone())])
                .unwrap_or_default(),
            (None, Some(repository)) => {
                let host = remotes
                    .iter()
                    .find(|remote| remote.repository.eq_ignore_ascii_case(repository))
                    .or(remotes.first())
                    .map_or_else(ForgeHost::github, |remote| remote.host.clone());
                vec![(host, repository.clone())]
            }
            _ => {
                let named = remotes
                    .iter()
                    .filter(|remote| remote.name == "upstream" || remote.name == "origin")
                    .collect::<Vec<_>>();
                let chosen = if named.is_empty() {
                    remotes.iter().collect()
                } else {
                    named
                };
                let mut candidates: Vec<(ForgeHost, String)> = Vec::new();
                for remote in chosen {
                    if !candidates
                        .iter()
                        .any(|(host, repository)| remote.names(host, repository))
                    {
                        candidates.push((remote.host.clone(), remote.repository.clone()));
                    }
                }
                candidates
            }
        };
        if candidates.is_empty() {
            return Err(Failure::Workspace(
                "no remote of the repository names a GitHub repository".to_owned(),
            ));
        }
        let mut not_found = None;
        for (host, repository) in candidates {
            let pull_request = PullRequestRef {
                forge: ForgeKind::GitHub,
                host: host.as_str().to_owned(),
                repository: repository.clone(),
                number: parsed.number,
            };
            match self
                .forge
                .pull_request(
                    &pull_request,
                    Priority::Interactive,
                    BatchPolicy::INTERACTIVE,
                )
                .await
            {
                Ok(read) => {
                    let detail = read.into_value();
                    self.sessions.record_pull_request_snapshot(
                        &detail.pull_request,
                        Some(&detail.url),
                        &detail.snapshot,
                    );
                    let base = remotes
                        .iter()
                        .find(|remote| remote.names(&host, &repository))
                        .cloned();
                    return Ok((detail, base, remotes));
                }
                // Nothing there, or a host no credential speaks for — a
                // remote that is no GitHub at all, say: the next is asked.
                Err(error) if looks_further(&error) => not_found = Some(error),
                Err(error) => return Err(Failure::Forge(error)),
            }
        }
        Err(Failure::Forge(not_found.unwrap_or_else(|| {
            ForgeError::new(ForgeErrorKind::NotFound, "no such pull request")
        })))
    }

    fn resolved(detail: &PullRequestDetail, base: Option<&ForgeRemote>) -> ResolvedPullRequest {
        ResolvedPullRequest {
            pull_request: detail.pull_request.clone(),
            url: detail.url.clone(),
            snapshot: detail.snapshot.clone(),
            head_sha: detail.head_sha.clone(),
            head_repository: detail.head_repository.clone(),
            is_cross_repository: detail.is_cross_repository,
            maintainer_can_modify: detail.maintainer_can_modify,
            base_remote: base.map(|remote| remote.name.clone()),
            body: detail.body.clone(),
        }
    }

    async fn checkout(
        &self,
        request: CheckoutPullRequestRequest,
    ) -> Result<PullRequestCheckout, Failure> {
        let (repository, checkout) = self.locate(&request.directory).await?;
        let (detail, base, remotes) = self.resolve(&request.directory, &request.reference).await?;
        let base = base.ok_or_else(|| {
            Failure::Refused(format!(
                "no remote of the repository names {}; add one to check the pull request out",
                detail.pull_request.repository
            ))
        })?;
        let push = if !detail.is_cross_repository {
            PullRequestPush::Remote {
                remote: base.name.clone(),
            }
        } else if let (true, Some(head)) = (
            detail.maintainer_can_modify,
            detail.head_repository.as_ref(),
        ) {
            match remotes.iter().find(|remote| remote.names(&base.host, head)) {
                Some(named) => PullRequestPush::Remote {
                    remote: named.name.clone(),
                },
                None => sibling_repository_url(&without_user(&base.url), &base.repository, head)
                    .map_or(PullRequestPush::ReadOnly, |url| PullRequestPush::Url {
                        url,
                    }),
            }
        } else {
            PullRequestPush::ReadOnly
        };
        let place = match request.mode {
            PullRequestCheckoutMode::Local => {
                let checkout = checkout.ok_or_else(|| {
                    Failure::Workspace("the directory is in no worktree".to_owned())
                })?;
                // Judged again once the guard is held; asked first, so a
                // refusal no fetch would change waits for none.
                if self.works_in(&repository.id, &checkout.root) {
                    return Err(PullRequestCheckoutRefusal::Working.into());
                }
                PullRequestCheckoutPlace::Local {
                    root: checkout.root,
                }
            }
            PullRequestCheckoutMode::Worktree => PullRequestCheckoutPlace::Worktree {
                fragment: format!(
                    "pr-{}-{}",
                    detail.pull_request.number,
                    naming::name_fragment(&detail.snapshot.title)
                ),
            },
        };
        let plan = PullRequestCheckoutPlan {
            number: detail.pull_request.number,
            base_remote: base.name.clone(),
            base_branch: detail.snapshot.base_branch.clone(),
            head_branch: detail.snapshot.head_branch.clone(),
            same_repository: !detail.is_cross_repository,
            push,
            place,
        };
        // Its remote may take as long as it likes: every Turn of the
        // Repository leases its Worktree under the guard, which is taken only
        // once there is something to check out.
        // The user asked for it, so it is fetched as their own Git would: with
        // the key or the credential helper this one Repository names, say.
        let fetching =
            self.source_control
                .fetch_pull_request(&repository.id, &request.directory, &plan);
        let fetched = SourceControlService::trusting(true, fetching).await?;
        let repository_id = repository.id.clone();
        let this = self.clone();
        // Seen through on its own, so a Client that goes away leaves no
        // checkout half made.
        let checked = tokio::spawn(async move {
            let _guard = this.source_control.mutation_guard(&repository.id).await;
            this.source_control
                .checkout_pull_request(
                    &repository,
                    &request.directory,
                    &plan,
                    &fetched,
                    &|root: &Path| this.works_in(&repository.id, root),
                )
                .await
        })
        .await
        .map_err(|error| Failure::Workspace(format!("the checkout stopped part way: {error}")))??;
        // The branch it is on has this pull request, as just read.
        let (status, changed) = self.branches.record_read(
            &BranchKey::new(&repository_id, &checked.branch),
            Some(branch_pull_request(&detail)),
        );
        if changed {
            self.sessions.publish_branch_pull_request(status);
        }
        let now = crate::protocol::SessionTimestamp::now();
        Ok(PullRequestCheckout {
            pull_request: Self::resolved(&detail, Some(&base)),
            execution_directory: ExecutionDirectory { path: checked.root },
            branch: checked.branch,
            is_on_pr_head: checked.is_on_pr_head,
            reused_worktree: checked.reused_worktree,
            pushable: checked.pushable,
            link: SessionPullRequestLink {
                pull_request: detail.pull_request.clone(),
                url: Some(detail.url.clone()),
                source: PullRequestLinkSource::Checkout,
                linked_at: now,
                snapshot: Some(detail.snapshot.clone()),
                watch: None,
            },
            // Sent as the user's own words, and somebody else's all the same.
            suggested_prompt: format!(
                "Work on PR #{}: {}",
                detail.pull_request.number,
                clean_line(&detail.snapshot.title, crate::issues::LINE_CHARS)
            ),
        })
    }

    /// A Worktree's status, and its branch's pull request where `reads_forge`:
    /// where not, as for a Peer that may not read GitHub here, nothing of
    /// GitHub is told and nothing asked of it (ADR-0114).
    async fn working_tree_status(
        &self,
        directory: &Path,
        reads_forge: bool,
    ) -> Result<WorkingTreeStatus, Failure> {
        let (repository, checkout) = self.locate(directory).await?;
        let local = self
            .source_control
            .working_tree_status(directory)
            .await
            .map_err(Failure::Workspace)?;
        // Looked at by one that may not read GitHub here, it is no branch to
        // keep reading in the background.
        if let Some(checkout) = checkout.as_ref().filter(|_| reads_forge) {
            self.branches.observe(&checkout.id);
        }
        let pull_request = local
            .branch
            .as_ref()
            .filter(|_| reads_forge)
            .and_then(|branch| {
                let key = BranchKey::new(&repository.id, branch);
                if self.branches.is_due(&key) {
                    self.refresh_behind(directory.to_owned(), key.clone(), ReadAgain::Due);
                }
                self.branches.cached(&key)
            });
        let target = async {
            match &local.branch {
                Some(branch) => self.push_target(directory, Some(branch)).await,
                None => None,
            }
        };
        let (push_target, new_branch_push_target) =
            tokio::join!(target, self.push_target(directory, None));
        Ok(WorkingTreeStatus {
            push_target,
            new_branch_push_target,
            ..working_tree_status_of(repository.id, local, pull_request)
        })
    }

    /// Where a push of `branch` from `directory` goes, or of a branch made
    /// there anew where none is named: none where it goes nowhere, which the
    /// push itself says why of.
    async fn push_target(&self, directory: &Path, branch: Option<&str>) -> Option<PushTarget> {
        // No branch may be named so, so nothing is configured of it.
        const NOT_MADE_YET: &str = ".new";
        let git = self.source_control.branch_actions().ok()?;
        let route = git
            .push_route(directory, branch.unwrap_or(NOT_MADE_YET))
            .await
            .ok()?;
        let url = self
            .source_control
            .remotes(directory)
            .await
            .ok()?
            .into_iter()
            .find(|remote| remote.name == route.remote)
            .map_or_else(|| route.remote.clone(), |remote| remote.url);
        let (host, repository) = self.forge.remote_target(&url).unzip();
        Some(PushTarget {
            remote: without_credentials(&route.remote).into_owned(),
            branch: branch.map(|_| route.branch),
            repository,
            host: host.map(|host| host.as_str().to_owned()),
        })
    }

    async fn branch_status(
        &self,
        request: BranchPullRequestStatusRequest,
    ) -> Result<BranchPullRequestStatus, Failure> {
        let (repository, checkout) = self.locate(&request.directory).await?;
        if let Some(checkout) = &checkout {
            self.branches.observe(&checkout.id);
        }
        let branch = match request.branch {
            Some(branch) => branch,
            None => self
                .source_control
                .branch_standing(&request.directory)
                .await
                .map_err(Failure::Workspace)?
                .branch
                .ok_or_else(|| {
                    Failure::Invalid("the worktree is on no branch with a commit".to_owned())
                })?,
        };
        let key = BranchKey::new(&repository.id, &branch);
        let cached = self.branches.cached(&key);
        let due = self.branches.is_due(&key);
        match cached {
            Some(cached) if !(request.refresh && due) => {
                if due {
                    self.refresh_behind(request.directory, key, ReadAgain::Due);
                }
                Ok(cached)
            }
            _ => {
                let _reading = self.reading_of(&key).lock_owned().await;
                // Whoever was reading it may have just found it.
                match self.branches.cached(&key) {
                    Some(found) if !self.branches.is_due(&key) => Ok(found),
                    _ => {
                        self.read_branch(&request.directory, &key, Priority::Interactive)
                            .await
                    }
                }
            }
        }
    }

    /// What whoever reads the branch `key` names for its status holds.
    fn reading_of(&self, key: &BranchKey) -> Arc<tokio::sync::Mutex<()>> {
        held(&self.reading).entry(key.clone()).or_default().clone()
    }

    /// Whether the branch `key` names is still to be read again, as `wanted`
    /// says why, by what is held of it now.
    fn is_wanted(&self, key: &BranchKey, wanted: &ReadAgain) -> bool {
        match wanted {
            ReadAgain::Due => self.branches.is_due(key),
            // A Forge that fails is asked no more often for a branch that
            // moves: it is read once its backoff passes, by whoever looks.
            ReadAgain::Moved { .. } if self.branches.is_backing_off(key) => false,
            ReadAgain::Moved { to, perhaps_opened } => {
                held(&self.read_at).get(key) != Some(to)
                    || *perhaps_opened
                        && self
                            .branches
                            .cached(key)
                            .is_some_and(|status| status.pull_request.is_none())
            }
            ReadAgain::Pushed => true,
        }
    }

    /// Reads the branch `key` names again behind whoever asked, on the
    /// background tier, once nobody else is reading it and where it is still
    /// `wanted` then.
    fn refresh_behind(&self, directory: PathBuf, key: BranchKey, wanted: ReadAgain) {
        let reading = self.reading_of(&key);
        let turn = match (reading.clone().try_lock_owned(), &wanted) {
            (Ok(turn), _) => Some(turn),
            // Whoever is reading it says when it is next due.
            (Err(_), ReadAgain::Due) => return,
            (Err(_), _) => None,
        };
        let this = self.clone();
        tokio::spawn(async move {
            let _turn = match turn {
                Some(turn) => turn,
                None => reading.lock_owned().await,
            };
            if this.is_wanted(&key, &wanted) {
                let _ = this
                    .read_branch(&directory, &key, Priority::Background)
                    .await;
            }
        });
    }

    /// Reads which pull request the branch `key` names has of the Forge now, keeps it, and announces it where a reader sees it changed. Its
    /// head is looked for in the repository its upstream is on, or else in
    /// `origin`'s; the pull request in `upstream`'s repository first, then
    /// `origin`'s.
    pub(super) async fn read_branch(
        &self,
        directory: &Path,
        key: &BranchKey,
        priority: Priority,
    ) -> Result<BranchPullRequestStatus, Failure> {
        let opened_before = held(&self.opened).get(key).copied();
        let remotes = self.forge_remotes(directory).await?;
        if remotes.is_empty() {
            return Err(Failure::Workspace(
                "no remote of the repository names a GitHub repository".to_owned(),
            ));
        }
        let standing = self
            .source_control
            .branch_standing(directory)
            .await
            .ok()
            .filter(|standing| standing.branch.as_deref() == Some(&key.branch));
        if let Some(head) = standing.as_ref().and_then(|on| on.head_sha.clone()) {
            held(&self.read_at).insert(key.clone(), head);
        }
        let upstream = standing.and_then(|on| on.upstream_ref);
        let (head_remote, head_branch) = upstream
            .as_deref()
            .and_then(|upstream| {
                remotes.iter().find_map(|remote| {
                    upstream
                        .strip_prefix(&format!("{}/", remote.name))
                        .map(|name| (remote, name.to_owned()))
                })
            })
            .unwrap_or_else(|| {
                let origin = remotes
                    .iter()
                    .find(|remote| remote.name == "origin")
                    .unwrap_or(&remotes[0]);
                (origin, key.branch.clone())
            });
        let head_owner = head_remote.owner().to_owned();
        let mut targets: Vec<&ForgeRemote> = Vec::new();
        for remote in remotes
            .iter()
            .filter(|remote| remote.name == "upstream" || remote.name == "origin")
            .chain(std::iter::once(head_remote))
        {
            if !targets
                .iter()
                .any(|target| target.names(&remote.host, &remote.repository))
            {
                targets.push(remote);
            }
        }
        let mut found = Ok(None);
        let mut answered = false;
        for target in targets {
            match self
                .forge
                .branch_pull_request(
                    &target.host,
                    &target.repository,
                    &head_branch,
                    &head_owner,
                    priority,
                )
                .await
            {
                Ok(Some(detail)) => {
                    found = Ok(Some(detail));
                    break;
                }
                Ok(None) => {
                    answered = true;
                    found = Ok(None);
                }
                Err(error) if looks_further(&error) => {
                    if !answered {
                        found = Err(error);
                    }
                }
                Err(error) => {
                    found = Err(error);
                    break;
                }
            }
        }
        // A fork's branch is found by neither its name here nor `origin`:
        // it says itself which pull request it was checked out for.
        if matches!(found, Ok(None))
            && let Ok(Some(checked_out)) = self
                .source_control
                .checked_out_pull_request(directory, &key.branch)
                .await
            && let Some(base) = remotes
                .iter()
                .find(|remote| remote.name == checked_out.remote)
        {
            let pull_request = PullRequestRef {
                forge: ForgeKind::GitHub,
                host: base.host.as_str().to_owned(),
                repository: base.repository.clone(),
                number: checked_out.number,
            };
            let policy = match priority {
                Priority::Background => BatchPolicy::BACKGROUND,
                _ => BatchPolicy::INTERACTIVE,
            };
            found = self
                .forge
                .refresh_pull_request(&pull_request, priority, policy)
                .await
                .map(|read| Some(read.into_value()));
        }
        if matches!(found, Ok(None))
            && held(&self.opened).get(key).copied() != opened_before
            && let Some(opened) = self.branches.cached(key)
        {
            return Ok(opened);
        }
        let (status, changed) = match &found {
            Ok(detail) => {
                if let Some(detail) = detail {
                    self.sessions.record_pull_request_snapshot(
                        &detail.pull_request,
                        Some(&detail.url),
                        &detail.snapshot,
                    );
                }
                self.branches
                    .record_read(key, detail.as_ref().map(branch_pull_request))
            }
            Err(error) => self.branches.record_failure(key, error),
        };
        if changed {
            self.sessions.publish_branch_pull_request(status.clone());
        }
        Ok(status)
    }

    /// How each of `pull_requests` stands, the checks of the first
    /// [`CHECKS_LISTED`] listed by name where `with_checks`: a person is
    /// reading them, so no more than [`CHECKS_AT_ONCE`] are read at a time, and
    /// each is kept while its checks stay fresh.
    async fn statuses(
        &self,
        pull_requests: Vec<PullRequestRef>,
        with_checks: bool,
    ) -> PullRequestStatuses {
        let listed = if with_checks {
            pull_requests.len().min(CHECKS_LISTED)
        } else {
            0
        };
        let (listed, rest) = pull_requests.split_at(listed);
        let checks = stream::iter(listed.to_vec())
            .map(|pull_request| async move {
                self.forge
                    .pull_request_checks(&pull_request, Priority::Interactive)
                    .await
                    .map(|read| {
                        let checks = read.checks.into_iter().map(Into::into).collect();
                        (read.detail, Some(checks))
                    })
            })
            .buffered(CHECKS_AT_ONCE)
            .collect::<Vec<_>>();
        let (mut read, rest) = tokio::join!(
            checks,
            self.forge
                .pull_request_statuses(rest, Priority::Interactive)
        );
        read.extend(
            rest.into_iter()
                .map(|read| read.map(|detail| (detail, None))),
        );
        let statuses = pull_requests
            .into_iter()
            .zip(read)
            .map(
                |(pull_request, read): (_, Result<_, ForgeError>)| match read {
                    Ok((detail, checks)) => {
                        self.sessions.record_pull_request_snapshot(
                            &detail.pull_request,
                            Some(&detail.url),
                            &detail.snapshot,
                        );
                        PullRequestStatus {
                            pull_request,
                            url: Some(detail.url),
                            snapshot: Some(detail.snapshot),
                            checks,
                            problem: None,
                        }
                    }
                    Err(error) => PullRequestStatus {
                        pull_request,
                        url: None,
                        snapshot: None,
                        checks: None,
                        problem: Some(Box::new(error.kind)),
                    },
                },
            )
            .collect();
        PullRequestStatuses { statuses }
    }

    /// Has `session_id` watch the pull request `request` names, linking it
    /// first where it is not. One not watched yet is read first, so that one
    /// which has ended already is answered as such, with nothing watched or
    /// linked, and so that checks running now are told of however soon they
    /// finish; a host that cannot say just now keeps no Watch from starting.
    ///
    /// One the Peer `peer` asks for is judged by its Posture Ceiling as its
    /// Prompt would be, before any host is asked anything and again as the
    /// Watch is kept ([`SessionStore::watch_pull_request`]).
    pub(crate) async fn watch(
        &self,
        session_id: SessionId,
        request: WatchPullRequestRequest,
        priority: Priority,
        peer: Option<&str>,
    ) -> Result<WatchPullRequestAnswer, WatchRefusal> {
        self.sessions
            .refuse_work_past_ceiling(session_id, peer, None)
            .map_err(WatchRefusal::PastCeiling)?;
        let pull_request = request
            .pull_request
            .normalized()
            .ok_or(PullRequestLinkError::InvalidPullRequest)?;
        let links = self
            .sessions
            .pull_request_links(session_id)
            .map_err(WatchRefusal::Link)?;
        let held = links
            .iter()
            .find(|link| link.pull_request.same_as(&pull_request));
        let mut link = SessionPullRequestLink {
            url: Some(pull_request.page()),
            pull_request: pull_request.clone(),
            source: PullRequestLinkSource::Manual,
            linked_at: crate::protocol::SessionTimestamp(0),
            snapshot: None,
            watch: None,
        };
        let mut checks = held
            .and_then(|link| link.snapshot.as_ref())
            .map(|snapshot| snapshot.checks_state);
        if held.is_none_or(|link| link.watch.is_none()) {
            let read = self
                .forge
                .refresh_pull_request(&pull_request, priority, BatchPolicy::INTERACTIVE)
                .await;
            match read {
                Ok(read) => {
                    let detail = read.into_value();
                    self.sessions.record_pull_request_snapshot(
                        &pull_request,
                        Some(&detail.url),
                        &detail.snapshot,
                    );
                    let state = detail.snapshot.state;
                    if matches!(state, PullRequestState::Merged | PullRequestState::Closed) {
                        return Ok(WatchPullRequestAnswer {
                            linked_pull_requests: self
                                .sessions
                                .pull_request_links(session_id)
                                .map_err(WatchRefusal::Link)?,
                            already_ended_state: Some(state),
                        });
                    }
                    checks = Some(detail.snapshot.checks_state);
                    link.url = Some(detail.url);
                    link.snapshot = Some(detail.snapshot);
                }
                Err(error) => match error.kind {
                    ForgeErrorKind::RateLimited { .. }
                    | ForgeErrorKind::UpstreamUnavailable
                    | ForgeErrorKind::Unknown => {
                        tracing::info!("a pull request is watched unread: {error}");
                    }
                    _ => return Err(WatchRefusal::Forge(error)),
                },
            }
        }
        let linked_pull_requests = self.sessions.watch_pull_request(
            session_id,
            link,
            request.until,
            checks == Some(PullRequestChecksState::Pending),
            peer,
        )?;
        Ok(WatchPullRequestAnswer {
            linked_pull_requests,
            already_ended_state: None,
        })
    }

    /// Reads what each of `links` names behind whoever linked it, and keeps
    /// it on every Session linking it.
    pub(crate) fn read_linked_behind(&self, links: &[SessionPullRequestLink]) {
        let pull_requests = links
            .iter()
            .filter(|link| link.snapshot.is_none())
            .map(|link| link.pull_request.clone())
            .collect::<Vec<_>>();
        if pull_requests.is_empty() {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            for read in this
                .forge
                .pull_request_statuses(&pull_requests, Priority::Background)
                .await
                .into_iter()
                .flatten()
            {
                this.sessions.record_pull_request_snapshot(
                    &read.pull_request,
                    Some(&read.url),
                    &read.snapshot,
                );
            }
        });
    }
}

/// Refuses the Peer asking of `directory` where it may not browse this
/// machine and `directory` is no Session's place here: Git read there is what
/// lies in it, which a Session's own Worktree is that Session's (ADR-0114).
#[allow(clippy::result_large_err)]
fn refuse_browsing(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    directory: &Path,
) -> Result<(), Response> {
    use crate::protocol::{PeerCapability, SessionError};
    let browses = super::brokered::asking_peer(state, headers)?
        .is_none_or(|peer| peer.grant.allows(PeerCapability::FilesystemRead));
    if browses || state.sessions.is_a_sessions_place(directory) {
        return Ok(());
    }
    Err(super::error_response(
        StatusCode::FORBIDDEN,
        SessionError::capability_required(PeerCapability::FilesystemRead),
    ))
}

async fn working_tree_status(State(state): State<AppState>, request: Request) -> Response {
    let headers = request.headers().clone();
    let request = match decode_session_command::<WorkingTreeStatusRequest>(
        &state,
        request,
        "working-tree status",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if let Err(refused) = refuse_browsing(&state, &headers, &request.directory) {
        return refused;
    }
    let reads_forge = match super::brokered::asking_peer(&state, &headers) {
        Ok(peer) => peer.is_none_or(|peer| {
            peer.grant
                .allows(crate::protocol::PeerCapability::ForgeRead)
        }),
        Err(response) => return response,
    };
    match state
        .pull_requests
        .working_tree_status(&request.directory, reads_forge)
        .await
    {
        Ok(status) => Json(status).into_response(),
        Err(failure) => failure.response(&state),
    }
}

async fn branch_pull_request_status(State(state): State<AppState>, request: Request) -> Response {
    let headers = request.headers().clone();
    let request = match decode_session_command::<BranchPullRequestStatusRequest>(
        &state,
        request,
        "branch pull request status",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if let Err(refused) = refuse_browsing(&state, &headers, &request.directory) {
        return refused;
    }
    match state.pull_requests.branch_status(request).await {
        Ok(status) => Json(status).into_response(),
        Err(failure) => failure.response(&state),
    }
}

async fn resolve_pull_request(State(state): State<AppState>, request: Request) -> Response {
    let headers = request.headers().clone();
    let request = match decode_session_command::<ResolvePullRequestRequest>(
        &state,
        request,
        "pull request resolution",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if let Err(refused) = refuse_browsing(&state, &headers, &request.directory) {
        return refused;
    }
    match state
        .pull_requests
        .resolve(&request.directory, &request.reference)
        .await
    {
        Ok((detail, base, _)) => {
            Json(PullRequests::resolved(&detail, base.as_ref())).into_response()
        }
        Err(failure) => failure.response(&state),
    }
}

async fn checkout_pull_request(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<CheckoutPullRequestRequest>(
        &state,
        request,
        "pull request checkout",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.pull_requests.checkout(request).await {
        Ok(checkout) => Json(checkout).into_response(),
        Err(failure) => failure.response(&state),
    }
}

async fn linked_sessions(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<PullRequestLinkedSessionsRequest>(
        &state,
        request,
        "linked sessions",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let pull_requests = request
        .pull_requests
        .into_iter()
        .map(|pull_request| PullRequestLinkedSessions {
            session_ids: state.sessions.sessions_linking_pull_request(&pull_request),
            pull_request,
        })
        .collect();
    Json(PullRequestLinkedSessionsAnswer { pull_requests }).into_response()
}

async fn pull_request_statuses(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<PullRequestStatusesRequest>(
        &state,
        request,
        "pull request statuses",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    Json(
        state
            .pull_requests
            .statuses(request.pull_requests, request.include_checks)
            .await,
    )
    .into_response()
}

fn link_refusal(error: PullRequestLinkError) -> Response {
    match error {
        PullRequestLinkError::HoldsNone(HoldsNoLinks::SessionNotFound) => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::SessionNotFound,
            "the session does not exist on this server",
        ),
        PullRequestLinkError::HoldsNone(HoldsNoLinks::Subagent) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SubagentSession,
            "a subagent's session links no pull request; its top-level session does",
        ),
        PullRequestLinkError::HoldsNone(HoldsNoLinks::Sidekick) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
            "a sidekick's own session links no pull request",
        ),
        PullRequestLinkError::TooMany => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::InvalidCommand,
            "The session links as many pull requests as it may; unlink one first",
        ),
        PullRequestLinkError::InvalidPullRequest => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "a pull request is named by its host, its owner/name repository and its number",
        ),
        PullRequestLinkError::Storage => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn link_pull_request(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<LinkPullRequestRequest>(
        &state,
        request,
        "pull request link",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.source == PullRequestLinkSource::Unknown {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "a pull request is linked for something done: manual, created, checkout or agent",
        );
    }
    let link = SessionPullRequestLink {
        url: request.pull_request.normalized().map(|named| named.page()),
        pull_request: request.pull_request,
        source: match request.source {
            PullRequestLinkSource::Referenced => PullRequestLinkSource::Manual,
            source => source,
        },
        linked_at: crate::protocol::SessionTimestamp(0),
        snapshot: None,
        watch: None,
    };
    match state.sessions.link_pull_request(session_id, link) {
        Ok(linked_pull_requests) => {
            state
                .pull_requests
                .read_linked_behind(&linked_pull_requests);
            Json(SessionPullRequestLinks {
                linked_pull_requests,
            })
            .into_response()
        }
        Err(error) => link_refusal(error),
    }
}

async fn unlink_pull_request(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<UnlinkPullRequestRequest>(
        &state,
        request,
        "pull request unlink",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .sessions
        .unlink_pull_request(session_id, &request.pull_request)
    {
        Ok(linked_pull_requests) => Json(SessionPullRequestLinks {
            linked_pull_requests,
        })
        .into_response(),
        Err(error) => link_refusal(error),
    }
}

fn watch_refusal(error: PullRequestLinkError) -> Response {
    let code = match error {
        PullRequestLinkError::HoldsNone(HoldsNoLinks::Subagent) => {
            SessionErrorCode::SubagentSession
        }
        PullRequestLinkError::HoldsNone(HoldsNoLinks::Sidekick) => {
            SessionErrorCode::SidekickWorkspaceSession
        }
        _ => return link_refusal(error),
    };
    session_error_response(
        StatusCode::CONFLICT,
        code,
        "Only a top-level workspace session can manage server watches.",
    )
}

fn list_watches(
    state: &AppState,
    session_id: SessionId,
    reads: bool,
    detail: Option<String>,
) -> Response {
    match state.sessions.server_watches(session_id) {
        Ok(watches) => {
            let answer = SessionWatches { watches, detail };
            Json(if reads {
                answer
            } else {
                answer.without_forge()
            })
            .into_response()
        }
        Err(error) => watch_refusal(error),
    }
}

async fn server_watches(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: axum::http::HeaderMap,
) -> Response {
    let reads = match super::reads_forge(&state, &headers) {
        Ok(reads) => reads,
        Err(response) => return response,
    };
    list_watches(&state, session_id, reads, None)
}

async fn stop_server_watch(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: axum::http::HeaderMap,
    request: Request,
) -> Response {
    let reads = match super::reads_forge(&state, &headers) {
        Ok(reads) => reads,
        Err(response) => return response,
    };
    let request =
        match decode_session_command::<StopServerWatchRequest>(&state, request, "stop watch").await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.sessions.stop_server_watch(session_id, &request.id) {
        Ok(()) => list_watches(&state, session_id, reads, None),
        Err(error) => watch_refusal(error),
    }
}

async fn watch_workflow(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    use crate::forge::workflows::{Target, parse_run_url};
    let peer = match super::brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let request = match decode_session_command::<crate::protocol::WatchWorkflowRunRequest>(
        &state,
        request,
        "workflow watch",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let Ok((repo, id, attempt)) = parse_run_url(&request.url) else {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "Enter a GitHub Actions run URL.",
        );
    };
    match state
        .pull_requests
        .watch_workflow(
            session_id,
            Target::Run { repo, id, attempt },
            None,
            Priority::Interactive,
            peer.as_deref(),
        )
        .await
    {
        Ok(answer) => list_watches(
            &state,
            session_id,
            true,
            answer.completed.map(|d| {
                format!(
                    "{} · attempt {} finished ({})",
                    d.run.name,
                    d.run.attempt,
                    d.run.conclusion.as_deref().unwrap_or("completed")
                )
            }),
        ),
        Err(WatchRefusal::Link(error)) => watch_refusal(error),
        Err(WatchRefusal::Forge(error)) => forge_error_response(&state, &error),
        Err(WatchRefusal::PastCeiling(past)) => {
            super::error_response(StatusCode::FORBIDDEN, past.error())
        }
    }
}

async fn watch_pull_request(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let peer = match super::brokered::asking_fingerprint(&state, request.headers()) {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let request = match decode_session_command::<WatchPullRequestRequest>(
        &state,
        request,
        "pull request watch",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.until == Some(PullRequestWatchUntil::Unknown) {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "a pull request is watched until its checks finish or until it is merged: checks or \
             merged",
        );
    }
    match state
        .pull_requests
        .watch(session_id, request, Priority::Interactive, peer.as_deref())
        .await
    {
        Ok(answer) => Json(answer).into_response(),
        Err(WatchRefusal::Link(error)) => link_refusal(error),
        Err(WatchRefusal::Forge(error)) => forge_error_response(&state, &error),
        Err(WatchRefusal::PastCeiling(past)) => {
            super::error_response(StatusCode::FORBIDDEN, past.error())
        }
    }
}

async fn unwatch_pull_request(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<UnwatchPullRequestRequest>(
        &state,
        request,
        "pull request unwatch",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .sessions
        .unwatch_pull_request(session_id, &request.pull_request)
    {
        Ok(linked_pull_requests) => Json(SessionPullRequestLinks {
            linked_pull_requests,
        })
        .into_response(),
        Err(error) => link_refusal(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        PullRequestChecksState, PullRequestMergeability, PullRequestReviewDecision,
        PullRequestSnapshot, SessionTimestamp,
    };

    #[test]
    fn git_s_own_words_for_a_refusal_are_told_without_what_they_give_away() {
        let failed = PullRequestCheckoutRefusal::Failed(
            "remote: \u{1b}[31mno\u{1b}[0m\u{202e}\nfatal: unable to access \
             'https://me:hunter2secret@github.com/acme/widget.git/'\n"
                .to_owned(),
        );
        assert_eq!(
            Failure::from(failed).words(),
            "remote: no\nfatal: unable to access \
             'https://[credential withheld]@github.com/acme/widget.git/'"
        );
    }

    fn merged(head_sha: &str, base: &str, state: PullRequestState) -> BranchPullRequestStatus {
        BranchPullRequestStatus {
            repository_id: RepositoryId("r".into()),
            branch: "feature".into(),
            pull_request: Some(BranchPullRequest {
                pull_request: PullRequestRef {
                    forge: ForgeKind::GitHub,
                    host: "github.com".into(),
                    repository: "o/r".into(),
                    number: 3,
                },
                url: "https://github.com/o/r/pull/3".into(),
                head_sha: head_sha.into(),
                snapshot: PullRequestSnapshot {
                    state,
                    is_draft: false,
                    title: "T".into(),
                    head_branch: "feature".into(),
                    base_branch: base.into(),
                    author: None,
                    checks_state: PullRequestChecksState::Success,
                    review_decision: PullRequestReviewDecision::Approved,
                    mergeability: PullRequestMergeability::Mergeable,
                    additions: 1,
                    deletions: 0,
                    changed_files: 1,
                    updated_at: SessionTimestamp(1),
                    synced_at: SessionTimestamp(1),
                },
            }),
            checked_at: SessionTimestamp(1),
            problem: None,
        }
    }

    fn local(head: &str) -> LocalWorkingTreeStatus {
        LocalWorkingTreeStatus {
            branch: Some("feature".into()),
            head_sha: Some(head.into()),
            default_base_branch: Some("origin/main".into()),
            ahead_of_default_count: 4,
            ..LocalWorkingTreeStatus::default()
        }
    }

    #[test]
    fn a_branch_merged_from_where_it_stands_is_shipped() {
        let id = || RepositoryId("r".into());
        let shipped = working_tree_status_of(
            id(),
            local("abc"),
            Some(merged("abc", "main", PullRequestState::Merged)),
        );
        assert!(shipped.shipped_by_merged_pr);
        assert_eq!(shipped.ahead_of_default_count, 0);
        for (head, base, state) in [
            ("def", "main", PullRequestState::Merged),
            ("abc", "release", PullRequestState::Merged),
            ("abc", "main", PullRequestState::Open),
        ] {
            let status =
                working_tree_status_of(id(), local("abc"), Some(merged(head, base, state)));
            assert!(!status.shipped_by_merged_pr, "{head} {base} {state:?}");
            assert_eq!(status.ahead_of_default_count, 4);
        }
        assert!(!working_tree_status_of(id(), local("abc"), None).shipped_by_merged_pr);
    }

    #[test]
    fn a_push_url_carries_no_user() {
        assert_eq!(
            without_user("https://***@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            without_user("git@github.com:o/r.git"),
            "git@github.com:o/r.git"
        );
        assert_eq!(
            without_user("https://github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
    }
}
