//! What source control does for a stacked git action, and reads for the copy
//! written for one (ADR-0109): a branch made where a Worktree stands, what is
//! changed staged and committed, and the branch pushed. Committing and
//! pushing run the user's own Git hooks, however long they take, so each is
//! watched as it runs: what its hooks say is told as they say it, and it is
//! stopped, with everything it started, once it is cancelled or its time is
//! up.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use async_trait::async_trait;
use tokio::sync::watch;

use super::CommitSummary;
use crate::protocol::{GitActionError, GitHookStream, WorkingTreeFile};

/// What a source control system does of stacked git actions, and reads for
/// the copy written for them, in the Worktree rooted at each `root`.
#[async_trait]
pub trait BranchActions: Send + Sync {
    /// Where the Worktree stands.
    async fn action_standing(&self, root: &Path) -> Result<ActionStanding, GitActionError>;
    /// Refuses `branch` unless it is a name a branch may have.
    async fn check_branch_name(&self, root: &Path, branch: &str) -> Result<(), GitActionError>;
    /// What a commit of everything changed, or of `paths` alone, would hold,
    /// each part of it cut to `budget`. Nothing is staged, and nothing written
    /// to the Repository: what is read of the Worktree is read into a place of
    /// its own, and a file too large to say anything of is named alone.
    async fn changes_to_commit(
        &self,
        root: &Path,
        paths: Option<&[String]>,
        budget: ChangeBudget,
    ) -> Result<CommitChanges, GitActionError>;
    /// Makes a branch named from `fragment`, as a Managed Worktree's is, where
    /// the Worktree stands, and has the Worktree on it with everything changed
    /// there as it was, recording `base` as the branch it was made from.
    /// Answers its name. No file changes, so nothing is checked out, and a
    /// `post-checkout` hook does not run. Asked under the Repository's mutation
    /// guard; refused where the Worktree no longer stands as `standing` says.
    async fn make_branch(
        &self,
        root: &Path,
        standing: &ActionStanding,
        fragment: &str,
        base: Option<&str>,
    ) -> Result<String, GitActionError>;
    /// Stages everything changed, or `paths` alone, in an index of the
    /// commit's own: what is staged in the Repository's stays as it is until
    /// the commit is made, and for good where none is. `shown` are the files
    /// whoever asked was told are in it: refused where any of them changed and
    /// is not. Asked under the
    /// Repository's mutation guard; refused where the Worktree no longer
    /// stands as `standing` says, or where there is nothing to commit.
    async fn stage_for_commit(
        &self,
        root: &Path,
        standing: &ActionStanding,
        paths: Option<&[String]>,
        shown: &[String],
    ) -> Result<StagedCommit, GitActionError>;
    /// Commits `staged` with `message`, running the Repository's hooks, which
    /// `watch` watches. Asked outside the mutation guard, however long they
    /// take. A commit made stands, and is answered, whatever stopped its
    /// hooks after; but one made on a commit other than the one `staged` was
    /// would undo that one's changes, so it is taken back and refused.
    async fn commit(
        &self,
        root: &Path,
        staged: &StagedCommit,
        message: &str,
        watch: &HookWatch<'_>,
    ) -> Result<MadeCommit, GitActionError>;
    /// Brings the Repository's own index up to `made`, for the files it
    /// commits, leaving whatever else is staged there. Asked once `staged` is
    /// committed, under the Repository's mutation guard. Until it is done the
    /// index reads as though the commit were undone; where it cannot be, why.
    async fn follow_commit(
        &self,
        root: &Path,
        staged: &StagedCommit,
        made: &MadeCommit,
    ) -> Result<(), String>;
    /// Where a push from `branch` goes: where it, or the pull request it was
    /// checked out for, is configured to, or else a branch of its own name on
    /// `origin`.
    async fn push_route(&self, root: &Path, branch: &str) -> Result<PushRoute, GitActionError>;
    /// Pushes `branch` along `route`, never forcing it, running the
    /// Repository's hooks, which `watch` watches. Asked outside the mutation
    /// guard, however long the remote takes.
    async fn push(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError>;
    /// Pushes `branch` to `route`'s branch at `url` and nowhere else, for an
    /// Agent that must have nothing it wrote run for it: from a Repository
    /// made for the push in `apart`, somewhere no Agent may write, so no hook
    /// runs and nothing the Repository at `root` names is read. Whether a hook
    /// would have had a say is for its caller to ask first
    /// ([`super::SourceControl::programs_run_by`]).
    async fn push_guarded(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        url: &str,
        apart: &Path,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError>;
    /// What the branch checked out commits that the branch `base` does not
    /// have, each part of it cut to `budget`.
    async fn branch_changes(
        &self,
        root: &Path,
        base: &str,
        budget: ChangeBudget,
    ) -> Result<BranchChanges, GitActionError>;
    /// Whether `remote` has the branch `branch`: asked of it, and where it
    /// does not answer in time, by whether it had one when last heard of.
    async fn remote_branch(
        &self,
        root: &Path,
        remote: &str,
        branch: &str,
    ) -> Result<RemoteBranch, GitActionError>;
    /// [`Self::remote_branch`], asked at `url` from a Repository of its own made
    /// in `apart` as [`Self::push_guarded`] is, for somebody whose Repository
    /// may say nothing of how its remotes are reached.
    async fn remote_branch_guarded(
        &self,
        root: &Path,
        remote: &str,
        branch: &str,
        url: &str,
        apart: &Path,
    ) -> Result<RemoteBranch, GitActionError>;
    /// The settings of the Repository at `root` itself that say how its remotes
    /// are reached, which nobody held to [`Self::remote_branch_guarded`] and
    /// [`Self::push_guarded`] has used for them.
    async fn settings_left_out(&self, root: &Path) -> Vec<String>;
    /// The subjects of the last `most` commits, newest first.
    async fn recent_subjects(&self, root: &Path, most: usize) -> Result<Vec<String>, String>;
    /// The Repository's pull request template, as the branch `base` has it,
    /// or else as the Worktree does.
    async fn pull_request_template(
        &self,
        root: &Path,
        base: Option<&str>,
    ) -> Option<PullRequestTemplate>;
}

/// Whether what is under way has been cancelled.
#[derive(Clone, Debug)]
pub struct Cancellation(watch::Receiver<bool>);

/// Cancels whatever holds its [`Cancellation`], once.
#[derive(Debug)]
pub struct Canceller(watch::Sender<bool>);

impl Canceller {
    pub fn new() -> (Self, Cancellation) {
        let (sender, receiver) = watch::channel(false);
        (Self(sender), Cancellation(receiver))
    }

    pub fn cancel(&self) {
        self.0.send_replace(true);
    }
}

impl Cancellation {
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Waits until it is cancelled: for ever, where nothing is left that
    /// could.
    pub async fn cancelled(&self) {
        let mut told = self.0.clone();
        if told.wait_for(|cancelled| *cancelled).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// One thing a Git hook did, as it did it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HookEvent {
    Started {
        hook: String,
    },
    /// One line it wrote, just as it wrote it, its line break aside.
    Output {
        stream: GitHookStream,
        line: String,
    },
    Finished {
        hook: String,
        exit_code: i64,
    },
}

/// How a Git command running the user's hooks is watched.
pub struct HookWatch<'a> {
    /// The longest it may take.
    pub timeout: Duration,
    /// How long it, its hooks and all they started are given to end once they
    /// are asked to, before they are ended.
    pub grace: Duration,
    pub cancellation: Cancellation,
    /// Told what its hooks do, as they do it.
    pub tell: &'a (dyn Fn(HookEvent) + Send + Sync),
}

/// The most of each thing read of a change for copy to be written from, in
/// bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangeBudget {
    pub summary: usize,
    pub patch: usize,
    pub log: usize,
}

/// Where a Worktree stands as a stacked git action finds it, read again just
/// before it changes anything.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActionStanding {
    /// The branch checked out, or none where `HEAD` is detached.
    pub branch: Option<String>,
    /// The commit it stands at, or none where the branch has none yet.
    pub head: Option<String>,
    /// The branch it was made from, where Shaman recorded one.
    pub recorded_base: Option<String>,
    /// The Repository's default branch, by the name it has in its own
    /// repository.
    pub default_branch: Option<String>,
    /// Whether files are left in conflict.
    pub conflicted: bool,
    /// Whether a merge or a cherry-pick waits to be concluded by a commit.
    pub concluding: bool,
}

impl ActionStanding {
    /// The branch a pull request from here merges into, where `asked` names
    /// none: the one the branch was made from, or the default branch.
    pub fn base(&self, asked: Option<&str>) -> Option<String> {
        asked
            .map(str::to_owned)
            .or_else(|| self.recorded_base.clone())
            .or_else(|| self.default_branch.clone())
    }
}

/// What a commit is to hold.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommitChanges {
    pub files: Vec<WorkingTreeFile>,
    /// How much of each file changes, as `git diff --stat` says it.
    pub summary: String,
    pub patch: String,
}

/// What a branch's own commits hold, against the branch it was made from; or,
/// where it has none yet, what is changed and still to be committed to it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BranchChanges {
    /// Newest first.
    pub commits: Vec<CommitSummary>,
    /// The files changed, where none of it is committed.
    pub files: Vec<WorkingTreeFile>,
    pub summary: String,
    pub patch: String,
}

/// What is staged to be committed, as [`BranchActions::stage_for_commit`]
/// left it.
#[derive(Debug)]
pub struct StagedCommit {
    /// The index it is staged in, with the directory holding it, which goes
    /// with it.
    pub(super) _directory: tempfile::TempDir,
    pub(super) index: PathBuf,
    /// The branch it is made on, and the commit that stood at.
    pub(super) branch: Option<String>,
    pub(super) parent: Option<String>,
    /// The tree it would have with no hook to change it, where Git says.
    pub(super) tree: Option<String>,
    /// The files it stages, as Git names them; none where they are more than
    /// are read.
    pub(super) files: Option<Vec<Vec<u8>>>,
    /// The files that were staged in the Repository's own index, and not
    /// asked for; none where which they are is not known.
    pub(super) staged_aside: Option<Vec<Vec<u8>>>,
}

/// A commit just made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MadeCommit {
    pub sha: String,
    pub subject: String,
}

/// Where a push from a branch goes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PushRoute {
    /// A remote's name, or a URL.
    pub remote: String,
    /// The branch there.
    pub branch: String,
    /// Whether the branch is to track it.
    pub set_upstream: bool,
    /// Where it stood there when last heard of.
    pub known_at: Option<String>,
    /// The one URL it may go to, whatever `remote` leads to by the time it
    /// does; none where it goes where that leads.
    pub only_to: Option<String>,
}

/// Where a remote leads, each URL as Git would dial it: with any credential
/// it carries, so never to be shown.
#[derive(Clone, Eq, PartialEq)]
pub struct RemoteLeads {
    pub name: String,
    /// Its URL as configured, with no credential.
    pub url: String,
    /// What it fetches from, and what it pushes to.
    pub fetches: Vec<String>,
    pub pushes: Vec<String>,
    /// Whether it names what it pushes to apart from what it fetches from.
    pub pushes_apart: bool,
}

impl std::fmt::Debug for RemoteLeads {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "RemoteLeads({:?})", self.name)
    }
}

/// Something Git does that runs what a Repository names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookedAct {
    Push,
    /// Making a Worktree, and checking its files out.
    NewWorktree,
}

/// What is known of a branch of a remote.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteBranch {
    There,
    Missing,
    /// The remote did not answer, and none was there when it last did.
    Unheard,
}

/// A branch just pushed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MadePush {
    pub sha: String,
    /// Whether it stood there already.
    pub up_to_date: bool,
}

/// A Repository's pull request template: where it is kept, and its text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequestTemplate {
    pub path: String,
    pub text: String,
}
