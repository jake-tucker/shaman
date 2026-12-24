//! The stacked git actions a Server runs at its user's asking, and the copy
//! written for one (ADR-0109): the routes asking for each, which a Peer may
//! ask over a Pairing as its own Client does, and the running of an action —
//! a new branch, a commit, a push and a pull request, as many of them as it
//! was asked for, one after another.
//!
//! One action runs in a Worktree at once, and another is refused rather than
//! made to wait on hooks that may take minutes; Worktrees run theirs beside
//! each other. The Repository's mutation guard is held only while refs or its
//! index change, never over a hook, a remote or an Errand, so where the
//! Worktree stands is read again under it, and whether a Session has begun
//! working there. What a phase did is never undone for what a later one could
//! not do: the action says what each came to, and is tried again from the one
//! that failed.
//!
//! An Agent's `create_pull_request` is an action like any other, begun here
//! and not by a route ([`GitActions::open_for_agent`], ADR-0112). It goes to
//! its own Workspace's repositories alone, and whether it still may change
//! anything is asked again just before the branch is pushed and before the
//! pull request is opened.

use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::{Path as AxumPath, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
};
use futures_util::future::BoxFuture;
use tokio::sync::watch;

use super::{
    AppState, decode_session_command, error_response, is_authenticated,
    pull_requests::{NewPullRequest, PullRequests, PushedBranch},
};
use crate::{
    clock::ServerClock,
    forge::Priority,
    git_actions::{ActionLog, CHANGE_BUDGET, CopyWriter, Follower, Secrets},
    protocol::{
        BranchPullRequest, CheckoutAssociation, CheckoutId, CopyProvenance, GIT_ACTION_EVENT,
        GIT_GENERATE_COMMIT_MESSAGE_PATH, GIT_GENERATE_PR_DRAFT_PATH,
        GIT_STACKED_ACTION_CANCEL_PATH, GIT_STACKED_ACTION_EVENTS_PATH, GIT_STACKED_ACTIONS_PATH,
        GenerateCommitMessageRequest, GeneratePullRequestDraftRequest, GeneratedCommitMessage,
        GeneratedPullRequestDraft, GitActionError, GitActionErrorKind, GitActionEventKind,
        GitActionEventsQuery, GitActionId, GitActionOutcome, GitActionPhase, GitBranchOutcome,
        GitCommitOutcome, GitHookStream, GitPullRequestOutcome, GitPushOutcome, GitStackedAction,
        PullRequestLinkSource, RepositoryId, SessionError, SessionErrorCode, SessionId,
        SessionPullRequestLink, SessionTimestamp, SourceControlAvailability,
        StackedGitActionRequest, StackedGitActionStarted, Workspace,
    },
    provider::wait_for_shutdown,
    sessions::{ForgeStand, SessionStore},
    source_control::{
        ActionStanding, BranchActions, BranchChanges, Cancellation, Canceller, CommitChanges,
        HookEvent, HookWatch, HookedAct, MadePush, PushRoute, RemoteBranch, SourceControlService,
        naming, without_credentials,
    },
};

/// How long past its grace an action being stopped takes to have ended.
const SETTLES_WITHIN: Duration = Duration::from_secs(1);
/// How many actions that have ended are kept for a Client to read again.
const ENDED_KEPT: usize = 32;
/// The most an Agent is told of what hooks wrote, in bytes, from its end.
const TOLD_AGENT_BYTES: usize = 3 * 1024;

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .post(GIT_GENERATE_COMMIT_MESSAGE_PATH, generate_commit_message)
        .post(GIT_GENERATE_PR_DRAFT_PATH, generate_pull_request_draft)
        .post(GIT_STACKED_ACTIONS_PATH, begin_action)
        .get(GIT_STACKED_ACTION_EVENTS_PATH, action_events)
        .post(GIT_STACKED_ACTION_CANCEL_PATH, cancel_action)
}

fn refused(kind: GitActionErrorKind, why: impl Into<String>) -> GitActionError {
    GitActionError::new(kind, why)
}

/// What a Server's stacked git actions are run with.
pub(super) struct GitActionParts {
    pub(super) pull_requests: PullRequests,
    pub(super) source_control: SourceControlService,
    pub(super) sessions: SessionStore,
    pub(super) copy: CopyWriter,
    pub(super) clock: ServerClock,
    /// The longest a commit or a push, its hooks among it, may take.
    pub(super) hook_timeout: Duration,
    /// How long either is given to end once it is asked to.
    pub(super) hook_grace: Duration,
    pub(super) secrets: Arc<Secrets>,
    /// Where a push is made apart from what an Agent may write.
    pub(super) apart: PathBuf,
    pub(super) shutdown: watch::Receiver<bool>,
}

/// The stacked git actions this Server runs, and those it lately ran.
#[derive(Clone)]
pub(crate) struct GitActions {
    parts: Arc<GitActionParts>,
    actions: Arc<Mutex<Actions>>,
    /// How many of them run, for a stopping Server to wait on.
    running: Arc<watch::Sender<usize>>,
    /// How many are making a commit, the Repository's index not yet brought
    /// up to it.
    committing: Arc<watch::Sender<usize>>,
}

/// One counted for as long as this is held.
struct Counted(Arc<watch::Sender<usize>>);

impl Counted {
    fn among(count: &Arc<watch::Sender<usize>>) -> Self {
        count.send_modify(|count| *count += 1);
        Self(count.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

#[derive(Default)]
struct Actions {
    /// Every action kept, the oldest first.
    kept: VecDeque<(GitActionId, Arc<KeptAction>)>,
    /// The action running in each Worktree.
    running: HashMap<CheckoutId, GitActionId>,
}

/// One action, for whoever follows or cancels it.
struct KeptAction {
    log: Arc<ActionLog>,
    canceller: Canceller,
}

/// A Worktree an action runs in, given up as this is dropped however the
/// action ends.
struct Claim {
    actions: Arc<Mutex<Actions>>,
    checkout: CheckoutId,
    _running: Counted,
}

impl Drop for Claim {
    fn drop(&mut self) {
        held(&self.actions).running.remove(&self.checkout);
    }
}

fn held(actions: &Mutex<Actions>) -> MutexGuard<'_, Actions> {
    actions.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The Worktree an action is asked for in.
#[derive(Clone)]
struct Place {
    repository: RepositoryId,
    checkout: CheckoutAssociation,
}

/// What an action was asked for, its blank words taken for none.
struct Asked {
    action: GitStackedAction,
    session: Option<SessionId>,
    feature_branch: bool,
    files: Option<Vec<String>>,
    draft: bool,
    base: Option<String>,
    message: Option<String>,
    title: Option<String>,
    body: Option<String>,
    expected_branch: Option<String>,
    expected_head: Option<String>,
    /// The files whoever asked was shown are committed, and those found changed
    /// as it was begun, none of which is to be left out unsaid.
    shown: Vec<String>,
    /// The Agent it is run for, where that is not the user.
    agent: Option<ForAgent>,
}

/// The Agent an action is run for, and what holds it.
pub(crate) struct ForAgent {
    /// The Workspace it works in, in whose Repository alone it acts.
    pub(crate) workspace: Workspace,
    /// Asked just before each change made on a Forge: how its Session stands
    /// now, or why it may make none.
    pub(crate) may_still: MayStill,
}

type MayStill = Box<dyn Fn() -> BoxFuture<'static, Result<ForgeStand, String>> + Send + Sync>;

/// The pull request an Agent asks for, of the branch checked out where it
/// works.
pub(crate) struct AgentPullRequest {
    pub(crate) directory: PathBuf,
    /// The Session to link it to, where the Agent's links any.
    pub(crate) session: Option<SessionId>,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) base: Option<String>,
    pub(crate) draft: bool,
    /// The commit the branch is to stand at, where the Agent said which.
    pub(crate) expected_head: Option<String>,
}

/// An action begun for an Agent. One still running when this is dropped is
/// cancelled, its Agent having given up on it; a pull request its host was
/// asked to open by then is taken up all the same.
pub(crate) struct AgentAction(Arc<KeptAction>);

impl Drop for AgentAction {
    fn drop(&mut self) {
        self.0.canceller.cancel();
    }
}

impl AgentAction {
    /// What it comes to once it ends, and the last of what its hooks wrote,
    /// holding nothing of `self`.
    pub(crate) fn ended(&self) -> impl Future<Output = (GitActionOutcome, String)> + use<> {
        let mut follower = self.0.log.follow(0);
        async move {
            let mut wrote = VecDeque::new();
            let mut bytes = 0;
            while let Some(told) = follower.next().await {
                match told.event {
                    GitActionEventKind::HookOutput { text, .. } => {
                        bytes += text.len() + 1;
                        wrote.push_back(text);
                        while bytes > TOLD_AGENT_BYTES && wrote.len() > 1 {
                            bytes -= wrote.pop_front().map_or(0, |line| line.len() + 1);
                        }
                    }
                    GitActionEventKind::ActionFinished { outcome }
                    | GitActionEventKind::ActionFailed { outcome } => {
                        return (*outcome, Vec::from(wrote).join("\n"));
                    }
                    _ => {}
                }
            }
            (stopped_part_way(), String::new())
        }
    }
}

/// What an action whose running failed is said to have come to.
fn stopped_part_way() -> GitActionOutcome {
    GitActionOutcome {
        branch: None,
        commit: None,
        push: None,
        pr: None,
        failed_phase: Some(GitActionPhase::Unknown),
        error: Some(refused(
            GitActionErrorKind::GitFailed,
            "the action stopped part way; see the server's log",
        )),
    }
}

impl Asked {
    /// `request`, read, or why it asks for nothing that can be done.
    fn of(request: StackedGitActionRequest) -> Result<(PathBuf, Self), GitActionError> {
        let invalid = |why: &str| refused(GitActionErrorKind::InvalidRequest, why);
        let action = request.action;
        if action == GitStackedAction::Unknown {
            return Err(invalid(
                "this server does not know that git action; update it and try again",
            ));
        }
        if request.feature_branch && !action.commits() {
            return Err(invalid(
                "a new branch is made for a commit, and this action makes none",
            ));
        }
        if request.file_paths.as_ref().is_some_and(Vec::is_empty) {
            return Err(invalid("no file was named to commit"));
        }
        let said = |words: Option<String>| words.filter(|words| !words.trim().is_empty());
        let mut shown = request.expected_files.unwrap_or_default();
        shown.extend(request.file_paths.iter().flatten().cloned());
        Ok((
            request.directory,
            Self {
                action,
                session: request.session_id,
                feature_branch: request.feature_branch,
                files: request.file_paths,
                draft: request.draft,
                base: said(request.base_branch).map(|base| base.trim().to_owned()),
                message: said(request.commit_message),
                title: said(request.pr_title).map(|title| title.trim().to_owned()),
                body: said(request.pr_body),
                expected_branch: request.expected_branch,
                expected_head: request.expected_head,
                shown,
                agent: None,
            },
        ))
    }

    /// Refuses a Worktree standing as `standing` says where that is not where
    /// whoever asked was shown it.
    fn refuse_moved(&self, standing: &ActionStanding) -> Result<(), GitActionError> {
        let moved = |why: String| {
            refused(
                GitActionErrorKind::WorktreeMoved,
                format!("{why} — look over what is there now, then ask again"),
            )
        };
        if let Some(expected) = &self.expected_branch
            && standing.branch.as_ref() != Some(expected)
        {
            return Err(moved(match &standing.branch {
                Some(branch) => format!("the worktree is on {branch} now, not on {expected}"),
                None => format!("the worktree is on no branch now, not on {expected}"),
            }));
        }
        if let Some(expected) = &self.expected_head
            && standing.head.as_ref() != Some(expected)
        {
            let short = |sha: &str| sha.get(..7).unwrap_or(sha).to_owned();
            let branch = standing.branch.as_deref().unwrap_or("the worktree");
            return Err(moved(match &standing.head {
                Some(head) => format!(
                    "{branch} has moved from {} to {} since this was confirmed",
                    short(expected),
                    short(head)
                ),
                None => format!(
                    "{branch} no longer has the commit {} this was confirmed at",
                    short(expected)
                ),
            }));
        }
        Ok(())
    }

    fn phases(&self) -> Vec<GitActionPhase> {
        [
            (self.feature_branch, GitActionPhase::Branch),
            (self.action.commits(), GitActionPhase::Commit),
            (
                self.action.pushes() || self.action.creates_pull_request(),
                GitActionPhase::Push,
            ),
            (self.action.creates_pull_request(), GitActionPhase::Pr),
        ]
        .into_iter()
        .filter_map(|(runs, phase)| runs.then_some(phase))
        .collect()
    }
}

impl GitActions {
    pub(super) fn new(parts: GitActionParts) -> Self {
        // What a push made apart left behind, its Server having died.
        if let Err(error) = std::fs::remove_dir_all(&parts.apart)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("what an earlier push left could not be removed: {error}");
        }
        Self {
            parts: Arc::new(parts),
            actions: Arc::default(),
            running: Arc::new(watch::Sender::new(0)),
            committing: Arc::new(watch::Sender::new(0)),
        }
    }

    fn git(&self) -> Result<&dyn BranchActions, GitActionError> {
        self.parts.source_control.branch_actions()
    }

    /// `error` as anyone may be shown it: Git's own words among it may name a
    /// remote with its credential.
    fn shown(&self, error: GitActionError) -> GitActionError {
        GitActionError {
            message: self.parts.secrets.clean(&error.message),
            ..error
        }
    }

    async fn place(&self, directory: &std::path::Path) -> Result<Place, GitActionError> {
        let reading = self.parts.source_control.resolve(directory, None).await;
        match (reading.workspace.repository, reading.checkout) {
            (Some(repository), Some(checkout)) => Ok(Place {
                repository: repository.id,
                checkout,
            }),
            _ if let SourceControlAvailability::Unavailable { reason } =
                reading.workspace.source_control =>
            {
                // One Git could not read, or was too slow to, may be in one.
                Err(refused(
                    GitActionErrorKind::GitFailed,
                    format!("Git could not read {}: {reason}", directory.display()),
                ))
            }
            _ => Err(refused(
                GitActionErrorKind::NoWorktree,
                format!("{} is in no Git worktree", directory.display()),
            )),
        }
    }

    /// Refuses while a Session works in the Worktree, naming each: what it
    /// changes would be committed half made, or from under it. One only
    /// Monitoring is in no one's way.
    fn refuse_working(&self, place: &Place) -> Result<(), GitActionError> {
        let working = self.parts.sessions.working_in_checkout(&place.checkout.id);
        if working.is_empty() {
            return Ok(());
        }
        let names = working
            .iter()
            .map(|session| format!("“{}”", session.title))
            .collect::<Vec<_>>()
            .join(", ");
        Err(GitActionError {
            kind: GitActionErrorKind::SessionsWorking,
            message: format!(
                "{names} {} working in this worktree; wait for {} to finish, or work in a \
                 worktree of its own",
                if working.len() == 1 { "is" } else { "are" },
                if working.len() == 1 { "it" } else { "them" },
            ),
            working_sessions: working,
        })
    }

    /// The branch a pull request from `standing` merges into, where `asked`
    /// names none: named as its own repository does, with no remote before it.
    async fn base(
        &self,
        place: &Place,
        standing: &ActionStanding,
        asked: Option<&str>,
    ) -> Result<String, GitActionError> {
        let base = standing.base(asked).ok_or_else(|| {
            refused(
                GitActionErrorKind::InvalidRequest,
                "the repository has no default branch to merge into; name one",
            )
        })?;
        let remotes = self
            .parts
            .source_control
            .remotes(&place.checkout.root)
            .await
            .unwrap_or_default();
        let bare = base.split_once('/').and_then(|(remote, branch)| {
            remotes
                .iter()
                .any(|named| named.name == remote)
                .then(|| branch.to_owned())
        });
        let base = bare.unwrap_or(base);
        // It is written into the Repository's configuration, and sent to its
        // Forge Host, so it is a branch's name or nothing.
        self.git()?
            .check_branch_name(&place.checkout.root, &base)
            .await?;
        Ok(base)
    }

    /// Begins what `request` asks for, answering its id once it is known to
    /// be something that can be done there now.
    async fn begin(&self, request: StackedGitActionRequest) -> Result<GitActionId, GitActionError> {
        let (directory, asked) = Asked::of(request)?;
        let place = self.place(&directory).await?;
        self.run(place, asked).await
    }

    /// Begins opening the pull request `asked` for `agent`, pushing its
    /// branch first where it must be: refused where the directory is not in
    /// the Agent's own Workspace's Repository.
    pub(crate) async fn open_for_agent(
        &self,
        agent: ForAgent,
        asked: AgentPullRequest,
    ) -> Result<AgentAction, GitActionError> {
        let begun = async {
            let place = self.place(&asked.directory).await?;
            if place.repository.workspace_id() != agent.workspace.id {
                return Err(refused(
                    GitActionErrorKind::InvalidRequest,
                    "your session works in another repository than its own workspace's, whose \
                     pull requests alone you may open",
                ));
            }
            let asked = Asked {
                action: GitStackedAction::CreatePr,
                session: asked.session,
                feature_branch: false,
                files: None,
                draft: asked.draft,
                base: asked.base,
                message: None,
                title: Some(asked.title),
                body: Some(asked.body),
                expected_branch: None,
                expected_head: asked.expected_head,
                shown: Vec::new(),
                agent: Some(agent),
            };
            self.kept(self.run(place, asked).await?)
        };
        begun
            .await
            .map(AgentAction)
            .map_err(|error| self.shown(error))
    }

    /// Begins `asked` at `place`.
    async fn run(&self, place: Place, mut asked: Asked) -> Result<GitActionId, GitActionError> {
        let id = GitActionId::default();
        let claim = self.claim(&place.checkout.id, id)?;
        if asked.action.commits() {
            self.refuse_working(&place)?;
        }
        let standing = self.git()?.action_standing(&place.checkout.root).await?;
        asked.refuse_moved(&standing)?;
        // Other Agents may work in the same Worktree, and what one asks to
        // have pushed is what is there as it asks.
        if asked.agent.is_some() {
            asked.expected_branch.clone_from(&standing.branch);
            asked.expected_head.clone_from(&standing.head);
        }
        let base = match standing.base(asked.base.as_deref()) {
            None if !asked.action.creates_pull_request() => None,
            _ => Some(self.base(&place, &standing, asked.base.as_deref()).await?),
        };
        let changed = self
            .refuse_unready(&place, &asked, &standing, base.as_deref())
            .await?;
        asked.shown.extend(changed);
        if asked.action.creates_pull_request()
            && let Some(base) = &base
        {
            let stand = match &asked.agent {
                None => None,
                Some(agent) => Some(
                    (agent.may_still)()
                        .await
                        .map_err(|why| refused(GitActionErrorKind::InvalidRequest, why))?,
                ),
            };
            let held = stand.as_ref().filter(|stand| !stand.unrestricted);
            let refusing = self.refuse_no_base(&place, &standing, base, held);
            SourceControlService::trusting(held.is_none(), refusing).await?;
        }

        let (canceller, cancellation) = Canceller::new();
        let log = ActionLog::new(self.parts.clock.clone());
        self.keep(
            id,
            KeptAction {
                log: log.clone(),
                canceller,
            },
        );
        log.tell(GitActionEventKind::ActionStarted {
            action: asked.action,
            phases: asked.phases(),
        });
        let run = Run {
            actions: self.clone(),
            place,
            asked,
            standing,
            base,
            log: log.clone(),
            cancellation,
            within_key: Default::default(),
            may_push_to: Vec::new(),
            outcome: GitActionOutcome {
                branch: None,
                commit: None,
                push: None,
                pr: None,
                failed_phase: None,
                error: None,
            },
        };
        let mut shutdown = self.parts.shutdown.clone();
        let actions = self.clone();
        // Seen through on its own, so a Client that goes away leaves it
        // running to be come back to.
        tokio::spawn(async move {
            let mut running = tokio::spawn(Box::pin(run.through()));
            let ran = tokio::select! {
                ran = &mut running => ran,
                () = wait_for_shutdown(&mut shutdown) => {
                    actions.cancel(id);
                    running.await
                }
            };
            let outcome = ran.unwrap_or_else(|error| {
                tracing::error!("a stacked git action stopped part way: {error}");
                stopped_part_way()
            });
            // The Worktree is given up first, so whoever hears that it ended
            // may begin another at once.
            drop(claim);
            let outcome = Box::new(outcome);
            log.tell(if outcome.error.is_some() {
                GitActionEventKind::ActionFailed { outcome }
            } else {
                GitActionEventKind::ActionFinished { outcome }
            });
        });
        Ok(id)
    }

    /// Refuses a pull request into a branch `base` that the repository it is
    /// opened in does not have, before anything is committed or pushed for it.
    /// The default branch is there as surely as the repository is. For an Agent
    /// `held` to what its Session was pinned to, and not trusted with what its
    /// Repository says of reaching its remotes, it is asked apart from that.
    async fn refuse_no_base(
        &self,
        place: &Place,
        standing: &ActionStanding,
        base: &str,
        held: Option<&ForgeStand>,
    ) -> Result<(), GitActionError> {
        if standing.default_branch.as_deref() == Some(base) {
            return Ok(());
        }
        let root = &place.checkout.root;
        // With none of its remotes on a Forge Host, opening it says so.
        let Some((remote, repository)) = self.parts.pull_requests.base_remote(root).await else {
            return Ok(());
        };
        let git = self.git()?;
        let asked = match held {
            None => git.remote_branch(root, &remote, base).await?,
            Some(stand) => {
                let url = self
                    .parts
                    .pull_requests
                    .agent_asks_at(stand, root, &remote)
                    .await
                    .map_err(|why| refused(GitActionErrorKind::InvalidRequest, why))?;
                git.remote_branch_guarded(root, &remote, base, &url, &self.parts.apart)
                    .await?
            }
        };
        let why = match asked {
            RemoteBranch::There => return Ok(()),
            RemoteBranch::Missing => format!("{repository} has no branch {base}"),
            RemoteBranch::Unheard => {
                let left_out = match held {
                    None => Vec::new(),
                    Some(_) => git.settings_left_out(root).await,
                };
                let without = if left_out.is_empty() {
                    String::new()
                } else {
                    format!(
                        " (the repository's own {} is not used for you)",
                        left_out.join(", ")
                    )
                };
                format!(
                    "{remote} could not be asked whether {repository} has a branch {base}\
                     {without}, and none is known here"
                )
            }
        };
        Err(refused(
            GitActionErrorKind::InvalidRequest,
            format!("{why}, so nothing was done: name another base branch to merge into"),
        ))
    }

    /// Refuses an action that can be told not to do what it is asked before
    /// any of it is done, answering what is changed where it commits all that
    /// is: as Git says of the Repository's own index, for what is staged by a
    /// copy of it to be held to.
    async fn refuse_unready(
        &self,
        place: &Place,
        asked: &Asked,
        standing: &ActionStanding,
        base: Option<&str>,
    ) -> Result<Vec<String>, GitActionError> {
        if !asked.feature_branch && standing.branch.is_none() {
            return Err(refused(
                GitActionErrorKind::DetachedHead,
                "the worktree is on no branch; make one for the change first",
            ));
        }
        if asked.action.creates_pull_request()
            && !asked.feature_branch
            && standing.branch.as_deref() == base
        {
            return Err(refused(
                GitActionErrorKind::OnBaseBranch,
                format!(
                    "the worktree is on {}, which the pull request would merge into; make a new \
                     branch for it",
                    base.unwrap_or_default()
                ),
            ));
        }
        if !asked.action.commits() {
            return Ok(Vec::new());
        }
        if standing.conflicted {
            return Err(refused(
                GitActionErrorKind::Conflicted,
                "files are left in conflict; resolve them first",
            ));
        }
        if standing.concluding && asked.files.is_some() {
            return Err(refused(
                GitActionErrorKind::Conflicted,
                "a merge is under way, which only a commit of every change concludes",
            ));
        }
        if asked.files.is_some() {
            return Ok(Vec::new());
        }
        let status = self
            .parts
            .source_control
            .working_tree_status(&place.checkout.root)
            .await
            .map_err(|why| refused(GitActionErrorKind::GitFailed, why))?;
        if !status.has_tracked_changes() && status.untracked.is_empty() && !standing.concluding {
            return Err(nothing_to_commit());
        }
        let tracked = status.staged.into_iter().chain(status.unstaged);
        Ok(tracked
            .map(|file| file.path)
            .chain(status.untracked)
            .collect())
    }

    /// Waits until no action runs: what a stopping Server, which has had each
    /// cancelled, gives their hooks to put away what they have begun. Not past
    /// what they are given, and a moment to be ended in.
    pub(super) async fn settle(&self) {
        let mut running = self.running.subscribe();
        let within = self.parts.hook_grace + SETTLES_WITHIN;
        let settled = running.wait_for(|running| *running == 0);
        if tokio::time::timeout(within, settled).await.is_err() {
            tracing::warn!("a git action was still running as the server stopped");
        }
    }

    /// Waits until no commit is being made, nor waits for the Repository's
    /// index to be brought up to it, without which it would read as undone.
    /// However a stop goes, it is bounded by whoever waits.
    pub(super) async fn commits_settled(&self) {
        let mut committing = self.committing.subscribe();
        let _ = committing.wait_for(|committing| *committing == 0).await;
    }

    fn claim(&self, checkout: &CheckoutId, id: GitActionId) -> Result<Claim, GitActionError> {
        let mut actions = held(&self.actions);
        if actions.running.contains_key(checkout) {
            return Err(refused(
                GitActionErrorKind::ActionAlreadyRunning,
                "another git action is running in this worktree; wait for it, or cancel it",
            ));
        }
        actions.running.insert(checkout.clone(), id);
        Ok(Claim {
            actions: self.actions.clone(),
            checkout: checkout.clone(),
            _running: Counted::among(&self.running),
        })
    }

    fn keep(&self, id: GitActionId, kept: KeptAction) {
        let mut actions = held(&self.actions);
        let ended = actions
            .kept
            .iter()
            .filter(|(_, kept)| kept.log.has_ended())
            .count();
        if ended >= ENDED_KEPT
            && let Some(oldest) = actions
                .kept
                .iter()
                .position(|(_, kept)| kept.log.has_ended())
        {
            actions.kept.remove(oldest);
        }
        actions.kept.push_back((id, Arc::new(kept)));
    }

    fn kept(&self, id: GitActionId) -> Result<Arc<KeptAction>, GitActionError> {
        held(&self.actions)
            .kept
            .iter()
            .find(|(kept, _)| *kept == id)
            .map(|(_, kept)| kept.clone())
            .ok_or_else(|| {
                refused(
                    GitActionErrorKind::ActionNotFound,
                    "this server keeps no such git action",
                )
            })
    }

    fn cancel(&self, id: GitActionId) -> bool {
        self.kept(id).is_ok_and(|kept| {
            kept.canceller.cancel();
            true
        })
    }

    async fn generate_commit_message(
        &self,
        request: GenerateCommitMessageRequest,
    ) -> Result<GeneratedCommitMessage, GitActionError> {
        let place = self.place(&request.directory).await?;
        let root = &place.checkout.root;
        let changes = self
            .changes_to_commit(root, request.file_paths.as_deref())
            .await?;
        let copy = self
            .parts
            .copy
            .commit_message(root, request.session_id, &changes, request.feature_branch)
            .await;
        Ok(GeneratedCommitMessage {
            branch: copy
                .branch
                .map(|fragment| format!("{}{fragment}", naming::BRANCH_PREFIX)),
            subject: copy.subject,
            body: copy.body,
            provenance: copy.provenance,
        })
    }

    async fn changes_to_commit(
        &self,
        root: &std::path::Path,
        files: Option<&[String]>,
    ) -> Result<CommitChanges, GitActionError> {
        let changes = self
            .git()?
            .changes_to_commit(root, files, CHANGE_BUDGET)
            .await?;
        if changes.files.is_empty() {
            return Err(nothing_to_commit());
        }
        Ok(changes)
    }

    async fn branch_changes(
        &self,
        root: &std::path::Path,
        base: &str,
    ) -> Result<BranchChanges, GitActionError> {
        let changes = self
            .git()?
            .branch_changes(root, base, CHANGE_BUDGET)
            .await?;
        if changes.commits.is_empty() {
            return Err(no_commits(base));
        }
        Ok(changes)
    }

    async fn generate_pull_request_draft(
        &self,
        request: GeneratePullRequestDraftRequest,
    ) -> Result<GeneratedPullRequestDraft, GitActionError> {
        let place = self.place(&request.directory).await?;
        let root = &place.checkout.root;
        let standing = self.git()?.action_standing(root).await?;
        let base = self
            .base(&place, &standing, request.base_branch.as_deref())
            .await?;
        let changes = match self
            .git()?
            .branch_changes(root, &base, CHANGE_BUDGET)
            .await?
        {
            // What is changed is what it would be of, once committed.
            changes if changes.commits.is_empty() => {
                let changes = self
                    .git()?
                    .changes_to_commit(root, None, CHANGE_BUDGET)
                    .await?;
                if changes.files.is_empty() {
                    return Err(no_commits(&base));
                }
                BranchChanges {
                    commits: Vec::new(),
                    files: changes.files,
                    summary: changes.summary,
                    patch: changes.patch,
                }
            }
            changes => changes,
        };
        let copy = self
            .parts
            .copy
            .pull_request(
                root,
                request.session_id,
                standing.branch.as_deref().unwrap_or("HEAD"),
                &base,
                &changes,
            )
            .await;
        Ok(GeneratedPullRequestDraft {
            title: copy.title,
            body: copy.body,
            base_branch: base,
            template: copy.template,
            provenance: copy.provenance,
        })
    }
}

fn no_commits(base: &str) -> GitActionError {
    refused(
        GitActionErrorKind::InvalidRequest,
        format!("the branch has nothing that {base} does not"),
    )
}

fn nothing_to_commit() -> GitActionError {
    refused(
        GitActionErrorKind::NothingToCommit,
        "there is nothing to commit",
    )
}

/// One action as it runs.
struct Run {
    actions: GitActions,
    place: Place,
    asked: Asked,
    /// Where the Worktree stands, as the action last left it.
    standing: ActionStanding,
    base: Option<String>,
    log: Arc<ActionLog>,
    cancellation: Cancellation,
    /// Whether a hook is part way through writing out a private key, on its
    /// standard output and on its standard error.
    within_key: [AtomicBool; 2],
    outcome: GitActionOutcome,
    /// The URLs an Agent's branch was found to be pushed to, and free to be.
    may_push_to: Vec<String>,
}

/// The message a commit is made with, and how it was come by where it was
/// not asked for.
struct Message {
    text: String,
    provenance: Option<CopyProvenance>,
}

impl Run {
    /// Runs every phase asked for, up to the first that fails, answering what
    /// each came to.
    async fn through(mut self) -> GitActionOutcome {
        if let Err((phase, error)) = self.phases().await {
            self.outcome.failed_phase = Some(phase);
            self.outcome.error = Some(self.actions.shown(error));
        }
        self.outcome
    }

    async fn phases(&mut self) -> Result<(), (GitActionPhase, GitActionError)> {
        use GitActionPhase::{Branch, Commit, Pr, Push};
        let action = self.asked.action;
        let mut message = None;
        if self.asked.feature_branch {
            self.begin(Branch)?;
            message = Some(self.make_branch().await.map_err(|error| (Branch, error))?);
        }
        if action.commits() {
            self.begin(Commit)?;
            self.commit(message)
                .await
                .map_err(|error| (Commit, error))?;
        }
        if !action.pushes() && !action.creates_pull_request() {
            return Ok(());
        }
        let branch = self.standing.branch.clone().unwrap_or_default();
        let route = self
            .unless_cancelled(async {
                self.git()?
                    .push_route(&self.place.checkout.root, &branch)
                    .await
            })
            .await
            .map_err(|error| (Push, error))?;
        self.refuse_landing(&route)
            .await
            .map_err(|error| (Push, error))?;
        if action.pushes() || route.known_at.is_none() || route.known_at != self.standing.head {
            self.begin(Push)?;
            self.push(&branch, &route)
                .await
                .map_err(|error| (Push, error))?;
        }
        if action.creates_pull_request() {
            self.begin(Pr)?;
            self.open_pull_request(&branch, &route)
                .await
                .map_err(|error| (Pr, error))?;
        }
        Ok(())
    }

    /// Says `phase` has started, unless the action was cancelled before it.
    fn begin(&self, phase: GitActionPhase) -> Result<(), (GitActionPhase, GitActionError)> {
        self.log.tell(GitActionEventKind::PhaseStarted { phase });
        if self.cancellation.is_cancelled() {
            return Err((phase, cancelled()));
        }
        Ok(())
    }

    /// Refuses an Agent's action before anything of it is done where its
    /// branch is one that what is pushed to has landed on, whether or not there
    /// is anything to push, or where its pull request would be opened in a
    /// repository that is not its to change.
    async fn refuse_landing(&mut self, route: &PushRoute) -> Result<(), GitActionError> {
        let Some(stand) = self.agent_stands().await? else {
            return Ok(());
        };
        self.opens_in_its_own(&stand).await?;
        let pull_requests = &self.actions.parts.pull_requests;
        let root = &self.place.checkout.root;
        self.may_push_to = self
            .unless_cancelled(async {
                pull_requests
                    .agent_lands_on(root, route, self.priority())
                    .await
                    .map_err(|why| refused(GitActionErrorKind::NotPushable, why))
            })
            .await?;
        Ok(())
    }

    /// Refuses to open the pull request anywhere the Agent whose Session stands
    /// as `stand` may not change.
    async fn opens_in_its_own(&self, stand: &ForgeStand) -> Result<(), GitActionError> {
        self.unless_cancelled(async {
            self.actions
                .parts
                .pull_requests
                .agent_opens_in(stand, &self.place.checkout.root)
                .await
                .map_err(|why| refused(GitActionErrorKind::InvalidRequest, why))
        })
        .await
    }

    /// How the Session of the Agent the action is run for stands now; none
    /// where it is run for the user. Asked again last before what it allows:
    /// what else is asked before that takes a while.
    async fn agent_stands(&self) -> Result<Option<ForgeStand>, GitActionError> {
        let Some(agent) = &self.asked.agent else {
            return Ok(None);
        };
        self.unless_cancelled(async {
            (agent.may_still)()
                .await
                .map(Some)
                .map_err(|why| refused(GitActionErrorKind::InvalidRequest, why))
        })
        .await
    }

    /// Pushes for the Agent whose Session stands as `stand`: to the one URL its
    /// route was found to lead to, and where the Agent is not one that runs
    /// what it likes, with nothing run that it could have written.
    async fn push_for(
        &self,
        stand: &ForgeStand,
        branch: &str,
        route: &PushRoute,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError> {
        let parts = &self.actions.parts;
        let root = &self.place.checkout.root;
        let not_pushable = |why| refused(GitActionErrorKind::NotPushable, why);
        let leads = self
            .unless_cancelled(async {
                parts
                    .pull_requests
                    .agent_pushes_to(stand, root, route)
                    .await
                    .map_err(not_pushable)
            })
            .await?;
        // Whether the branch may be pushed to was asked where it led then.
        if leads.pushes != self.may_push_to {
            return Err(not_pushable(
                "where the branch is pushed to was changed meanwhile, so it was not; call this \
                 again"
                    .to_owned(),
            ));
        }
        let url = leads.pushes.into_iter().next().unwrap_or_default();
        if stand.unrestricted {
            self.stands_as(stand).await?;
            let route = PushRoute {
                // One it names apart is already the one checked, and naming it
                // twice would push twice.
                only_to: (!leads.pushes_apart).then_some(url),
                ..route.clone()
            };
            return self.git()?.push(root, branch, &route, watch).await;
        }
        let programs = parts
            .source_control
            .programs_run_by(root, HookedAct::Push)
            .await
            .map_err(|why| {
                not_pushable(format!(
                    "whether a hook runs for the push could not be read, so it was not made: {why}"
                ))
            })?;
        if !programs.is_empty() {
            return Err(not_pushable(format!(
                "the push would run {}, which your session does not let you run unasked, so it is \
                 not run for you here; push the branch yourself, with git push, and call this \
                 again",
                programs.join(" and ")
            )));
        }
        self.stands_as(stand).await?;
        self.git()?
            .push_guarded(root, branch, route, &url, &parts.apart, watch)
            .await
    }

    /// Refuses where the Agent's Session may change nothing now, or runs under
    /// another posture than it did as `stand` was read, and where its Worktree
    /// was moved since it asked.
    async fn stands_as(&self, stand: &ForgeStand) -> Result<(), GitActionError> {
        let root = &self.place.checkout.root;
        let standing = self
            .unless_cancelled(async { self.git()?.action_standing(root).await })
            .await?;
        self.asked.refuse_moved(&standing)?;
        match self.agent_stands().await? {
            Some(now) if now.unrestricted != stand.unrestricted => Err(refused(
                GitActionErrorKind::InvalidRequest,
                "what your session may do was changed meanwhile; call this again",
            )),
            _ => Ok(()),
        }
    }

    /// Who waits on what is asked of a Forge Host.
    fn priority(&self) -> Priority {
        match self.asked.agent {
            Some(_) => Priority::Broker,
            None => Priority::Interactive,
        }
    }

    fn git(&self) -> Result<&dyn BranchActions, GitActionError> {
        self.actions.git()
    }

    /// What `doing` comes to, given up at once where the action is cancelled:
    /// for what leaves nothing half done, an Errand among it, which is then
    /// recorded abandoned.
    async fn unless_cancelled<T>(
        &self,
        doing: impl Future<Output = Result<T, GitActionError>>,
    ) -> Result<T, GitActionError> {
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(cancelled()),
            done = doing => done,
        }
    }

    /// The Repository's mutation guard, once no one else holds it, with no
    /// Session working in the Worktree as it is taken.
    async fn guarded(&self) -> Result<tokio::sync::OwnedMutexGuard<()>, GitActionError> {
        let guard = self
            .unless_cancelled(async {
                Ok(self
                    .actions
                    .parts
                    .source_control
                    .mutation_guard(&self.place.repository)
                    .await)
            })
            .await?;
        self.actions.refuse_working(&self.place)?;
        Ok(guard)
    }

    /// The message to commit with: the one asked for, or else one written for
    /// the change, with a name for a new branch where `names_branch`.
    async fn message(
        &self,
        names_branch: bool,
    ) -> Result<(Message, Option<String>), GitActionError> {
        let root = &self.place.checkout.root;
        let files = self.asked.files.as_deref();
        // Read whoever writes the message, where a branch waits on there being
        // something to commit to it.
        let asked = self.asked.message.clone();
        if let Some(text) = asked {
            if names_branch {
                self.unless_cancelled(self.actions.changes_to_commit(root, files))
                    .await?;
            }
            let subject = text.trim_start().lines().next().unwrap_or_default();
            let fragment = names_branch.then(|| naming::name_fragment(subject));
            let provenance = None;
            return Ok((Message { text, provenance }, fragment));
        }
        let changes = self
            .unless_cancelled(self.actions.changes_to_commit(root, files))
            .await?;
        let copy = self
            .unless_cancelled(async {
                Ok(self
                    .actions
                    .parts
                    .copy
                    .commit_message(root, self.asked.session, &changes, names_branch)
                    .await)
            })
            .await?;
        Ok((
            Message {
                text: copy.message(),
                provenance: Some(copy.provenance),
            },
            copy.branch,
        ))
    }

    /// Makes the branch the commit is to be on, answering the message written
    /// along with its name.
    async fn make_branch(&mut self) -> Result<Message, GitActionError> {
        let (message, fragment) = self.message(true).await?;
        let guard = self.guarded().await?;
        let name = self
            .git()?
            .make_branch(
                &self.place.checkout.root,
                &self.standing,
                &fragment.unwrap_or_else(|| naming::name_fragment("")),
                self.base.as_deref(),
            )
            .await?;
        drop(guard);
        self.standing.branch = Some(name.clone());
        self.standing.recorded_base = self.base.clone();
        self.outcome.branch = Some(GitBranchOutcome { name });
        Ok(message)
    }

    async fn commit(&mut self, message: Option<Message>) -> Result<(), GitActionError> {
        let message = match message {
            Some(message) => message,
            None => self.message(false).await?.0,
        };
        let root = &self.place.checkout.root;
        let guard = self.guarded().await?;
        let staged = self
            .git()?
            .stage_for_commit(
                root,
                &self.standing,
                self.asked.files.as_deref(),
                &self.asked.shown,
            )
            .await?;
        drop(guard);
        self.actions.refuse_working(&self.place)?;
        let tell = |event| self.tell(event);
        // Held until the index has followed it.
        let committing = Counted::among(&self.actions.committing);
        let made = self
            .git()?
            .commit(root, &staged, &message.text, &self.watch(&tell))
            .await?;
        self.standing.head = Some(made.sha.clone());
        // Until the Repository's own index follows it, the commit reads as
        // though it were undone, so this is seen through whoever works or
        // cancels meanwhile.
        let followed = {
            let _guard = self
                .actions
                .parts
                .source_control
                .mutation_guard(&self.place.repository)
                .await;
            self.git()?.follow_commit(root, &staged, &made).await
        };
        drop(committing);
        let index_problem = followed.err().map(|why| {
            let why = self.actions.parts.secrets.clean(&why);
            tracing::warn!("the index was not brought up to a commit: {why}");
            format!(
                "the commit was made, but what is staged could not be brought up to it ({why}), \
                 so its changes read as though they were undone: before you commit again, run \
                 `git reset` in {}, which unstages all that is staged and changes no file \
                 itself",
                root.display()
            )
        });
        self.outcome.commit = Some(GitCommitOutcome {
            subject: self.actions.parts.secrets.clean(&made.subject),
            sha: made.sha,
            copy: message.provenance,
            index_problem,
        });
        Ok(())
    }

    fn watch<'a>(&self, tell: &'a (dyn Fn(HookEvent) + Send + Sync)) -> HookWatch<'a> {
        HookWatch {
            timeout: self.actions.parts.hook_timeout,
            grace: self.actions.parts.hook_grace,
            cancellation: self.cancellation.clone(),
            tell,
        }
    }

    fn tell(&self, event: HookEvent) {
        self.log.tell(match event {
            HookEvent::Started { hook } => GitActionEventKind::HookStarted { hook },
            HookEvent::Output { stream, line } => {
                let held = &self.within_key[usize::from(stream != GitHookStream::Stdout)];
                let mut within_key = held.load(Ordering::Relaxed);
                let text = self
                    .actions
                    .parts
                    .secrets
                    .clean_line(&line, &mut within_key);
                held.store(within_key, Ordering::Relaxed);
                GitActionEventKind::HookOutput { stream, text }
            }
            HookEvent::Finished { hook, exit_code } => {
                GitActionEventKind::HookFinished { hook, exit_code }
            }
        });
    }

    async fn push(&mut self, branch: &str, route: &PushRoute) -> Result<(), GitActionError> {
        let root = &self.place.checkout.root;
        let tell = |event| self.tell(event);
        let watch = self.watch(&tell);
        let made = match self.agent_stands().await? {
            Some(stand) => self.push_for(&stand, branch, route, &watch).await?,
            None => self.git()?.push(root, branch, route, &watch).await?,
        };
        self.actions
            .parts
            .pull_requests
            .branch_pushed(PushedBranch {
                repository: &self.place.repository,
                root,
                branch,
                route,
                head: &made.sha,
                up_to_date: made.up_to_date,
            });
        self.outcome.push = Some(GitPushOutcome {
            remote: without_credentials(&route.remote).into_owned(),
            branch: route.branch.clone(),
            sha: made.sha,
            up_to_date: made.up_to_date,
        });
        Ok(())
    }

    async fn open_pull_request(
        &mut self,
        branch: &str,
        route: &PushRoute,
    ) -> Result<(), GitActionError> {
        let parts = self.actions.parts.clone();
        let root = &self.place.checkout.root;
        let base = self.base.clone().unwrap_or_default();
        let open = self
            .unless_cancelled(parts.pull_requests.open_pull_request_of(
                &self.place.repository,
                root,
                branch,
                self.priority(),
            ))
            .await?;
        let already_open = open.is_some();
        let mut provenance = None;
        let opened = match open {
            Some(open) => open,
            None => {
                let (title, body) = match (&self.asked.title, &self.asked.body) {
                    (Some(title), Some(body)) => (title.clone(), body.clone()),
                    (title, body) => {
                        let changes = self
                            .unless_cancelled(self.actions.branch_changes(root, &base))
                            .await?;
                        let copy = self
                            .unless_cancelled(async {
                                Ok(parts
                                    .copy
                                    .pull_request(root, self.asked.session, branch, &base, &changes)
                                    .await)
                            })
                            .await?;
                        provenance = Some(copy.provenance);
                        (
                            title.clone().unwrap_or(copy.title),
                            body.clone().unwrap_or(copy.body),
                        )
                    }
                };
                if let Some(stand) = self.agent_stands().await? {
                    self.opens_in_its_own(&stand).await?;
                    self.agent_stands().await?;
                }
                if self.cancellation.is_cancelled() {
                    return Err(cancelled());
                }
                // Seen through once asked: the host may open it whatever
                // becomes of the asking.
                parts
                    .pull_requests
                    .open_new_pull_request(
                        NewPullRequest {
                            repository: &self.place.repository,
                            root,
                            branch,
                            route,
                            base: &base,
                            title: &title,
                            body: &body,
                            draft: self.asked.draft,
                        },
                        self.priority(),
                    )
                    .await?
            }
        };
        // One that was open already was opened by somebody else: the Session
        // is told of it, as whoever asked would have it be.
        let source = match (already_open, &self.asked.agent) {
            (false, _) => PullRequestLinkSource::Created,
            (true, Some(_)) => PullRequestLinkSource::Agent,
            (true, None) => PullRequestLinkSource::Manual,
        };
        let linked = self.link(&opened, source).await;
        self.outcome.pr = Some(GitPullRequestOutcome {
            title: opened.snapshot.title.clone(),
            base_branch: opened.snapshot.base_branch.clone(),
            is_draft: opened.snapshot.is_draft,
            pull_request: opened.pull_request,
            url: opened.url,
            already_open,
            linked,
            copy: provenance,
        });
        Ok(())
    }

    /// Links `opened` to the Session the action was asked from, where that is
    /// one that links pull requests: a top-level one. One it links already
    /// goes on saying what first linked it.
    async fn link(&self, opened: &BranchPullRequest, source: PullRequestLinkSource) -> bool {
        let Some(session) = self.asked.session else {
            return false;
        };
        let sessions = &self.actions.parts.sessions;
        let _in_use = match sessions.hydrate(session).await {
            Ok(in_use) => in_use,
            Err(error) => {
                tracing::warn!(%session, %error, "a pull request was not linked to its Session");
                return false;
            }
        };
        sessions
            .link_pull_request(
                session,
                SessionPullRequestLink {
                    pull_request: opened.pull_request.clone(),
                    url: Some(opened.url.clone()),
                    source,
                    linked_at: SessionTimestamp(0),
                    snapshot: Some(opened.snapshot.clone()),
                    watch: None,
                },
            )
            .is_ok()
    }
}

fn cancelled() -> GitActionError {
    refused(GitActionErrorKind::Cancelled, "the action was cancelled")
}

/// `error` as a route answers it: its kind beside its words.
fn refusal(state: &AppState, error: GitActionError) -> Response {
    let error = state.git_actions.shown(error);
    let status = match error.kind {
        GitActionErrorKind::ActionNotFound => StatusCode::NOT_FOUND,
        GitActionErrorKind::InvalidRequest => StatusCode::BAD_REQUEST,
        GitActionErrorKind::NoWorktree | GitActionErrorKind::GitFailed => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        _ => StatusCode::CONFLICT,
    };
    error_response(
        status,
        SessionError {
            code: SessionErrorCode::GitActionRefused,
            message: error.message.clone(),
            unreachable: None,
            identity_problem: None,
            required_capability: None,
            posture_ceiling: None,
            forge: None,
            issue: None,
            git_action: Some(Box::new(error)),
        },
    )
}

async fn generate_commit_message(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command(&state, request, "commit message").await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.git_actions.generate_commit_message(request).await {
        Ok(copy) => Json(copy).into_response(),
        Err(error) => refusal(&state, error),
    }
}

async fn generate_pull_request_draft(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command(&state, request, "pull request draft").await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.git_actions.generate_pull_request_draft(request).await {
        Ok(copy) => Json(copy).into_response(),
        Err(error) => refusal(&state, error),
    }
}

async fn begin_action(State(state): State<AppState>, request: Request) -> Response {
    let headers = request.headers().clone();
    let request: StackedGitActionRequest =
        match decode_session_command(&state, request, "git action").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    // What reaches GitHub of it takes a Peer's being let change GitHub, beside
    // operating Sessions, which its route takes (ADR-0114). One this build
    // does not know may.
    let reaches_github = request.action.pushes()
        || request.action.creates_pull_request()
        || request.action == GitStackedAction::Unknown;
    if reaches_github
        && let Err(refused) = super::brokered::refuse_peer_lacking(
            &state,
            &headers,
            crate::protocol::PeerCapability::ForgeWrite,
        )
    {
        return refused;
    }
    match state.git_actions.begin(request).await {
        Ok(action_id) => Json(StackedGitActionStarted { action_id }).into_response(),
        Err(error) => refusal(&state, error),
    }
}

async fn cancel_action(
    State(state): State<AppState>,
    AxumPath(action_id): AxumPath<GitActionId>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.git_actions.kept(action_id) {
        // One that has ended has nothing left to cancel, which is no failure
        // of whoever asked just too late.
        Ok(kept) => {
            kept.canceller.cancel();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => refusal(&state, error),
    }
}

async fn action_events(
    State(state): State<AppState>,
    AxumPath(action_id): AxumPath<GitActionId>,
    Query(query): Query<GitActionEventsQuery>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let kept = match state.git_actions.kept(action_id) {
        Ok(kept) => kept,
        Err(error) => return refusal(&state, error),
    };
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // A Peer that may not read GitHub here is told of a pull request opened
    // by which it is alone (ADR-0114).
    let reads_forge = match super::brokered::asking_peer(&state, &headers) {
        Ok(peer) => peer.is_none_or(|peer| {
            peer.grant
                .allows(crate::protocol::PeerCapability::ForgeRead)
        }),
        Err(response) => return response,
    };
    let follower = kept.log.follow(query.after_seq.unwrap_or_default());
    let events = futures_util::stream::unfold(
        (follower, shutdown),
        move |(mut follower, mut shutdown): (Follower, _)| async move {
            let event = tokio::select! {
                biased;
                event = follower.next() => event?,
                _ = shutdown.changed() => return None,
            };
            let event = if reads_forge {
                event
            } else {
                event.without_forge()
            };
            let sent = Event::default()
                .event(GIT_ACTION_EVENT)
                .id(event.seq.to_string())
                .json_data(&event)
                .expect("git action events always serialize");
            Some((
                Ok::<_, std::convert::Infallible>(sent),
                (follower, shutdown),
            ))
        },
    );
    Sse::new(events)
        .keep_alive(KeepAlive::new().interval(state.timings.sse_keepalive_interval))
        .into_response()
}
