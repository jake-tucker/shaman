//! What source control does for a stacked git action, and reads for the copy
//! written for one (ADR-0109): a branch made where a Worktree stands, what is
//! changed staged and committed, and the branch pushed. Committing and
//! pushing run the user's own Git hooks, however long they take, so each is
//! watched as it runs: what its hooks say is told as they say it, and it is
//! stopped, with everything it started, once it is cancelled or its time is
//! up.

use std::{path::PathBuf, time::Duration};

use tokio::sync::watch;

use super::CommitSummary;
use crate::protocol::{GitHookStream, WorkingTreeFile};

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

/// What a branch's own commits hold, against the branch it was made from.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BranchChanges {
    /// Newest first.
    pub commits: Vec<CommitSummary>,
    pub summary: String,
    pub patch: String,
}

/// What is staged to be committed, as
/// [`super::SourceControl::stage_for_commit`] left it.
#[derive(Debug)]
pub struct StagedCommit {
    /// The index of its own the files asked for alone are staged in, with the
    /// directory holding it, which goes with it.
    pub(super) apart: Option<StagedApart>,
    /// The commit it is made on.
    pub(super) parent: Option<String>,
}

#[derive(Debug)]
pub(super) struct StagedApart {
    pub(super) _directory: tempfile::TempDir,
    pub(super) index: PathBuf,
    /// The files it stages, as Git names them, each ended by a NUL.
    pub(super) files: Vec<Vec<u8>>,
    /// The files that were staged in the Repository's own index.
    pub(super) staged_before: Vec<Vec<u8>>,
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
