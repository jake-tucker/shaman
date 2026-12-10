//! Where git actions act, and what they are offered from: each Worktree's
//! working-tree status as its Server last read it, and the pull request its
//! branch has.

use std::path::PathBuf;
use std::sync::Arc;

use shaman_protocol::{
    BranchPullRequestStatus, BranchPullRequestStatusRequest, CheckoutId, GitStackedAction, Outlook,
    PullRequestState, RepositoryId, SessionId, SessionReference, WorkingTreeChange,
    WorkingTreeStatus,
};

use super::{Pending, PullRequestWork, WorkFailure, WorkRequest, WorkResponse, evict_oldest};

/// How many Worktrees' statuses are held to be shown again.
const TREES_KEPT: usize = 64;
/// How many branches' pull requests are held.
const BRANCHES_KEPT: usize = 512;

/// One Worktree, on the Server whose it is.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorktreeAt {
    pub origin: Outlook,
    pub checkout: CheckoutId,
}

/// Where a git action acts: a Worktree, its root, and the Session it is asked
/// from, where it is asked from one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Workplace {
    pub at: WorktreeAt,
    pub root: PathBuf,
    pub session: Option<SessionId>,
}

impl Workplace {
    /// The Session it is asked from, on the Server that Worktree is on.
    pub(super) fn session_reference(&self) -> Option<SessionReference> {
        Some(SessionReference::new(self.at.origin.clone(), self.session?))
    }
}

/// A Worktree's status, as its Server last read it.
#[derive(Clone, Debug, Default)]
pub(super) struct HeldTree {
    status: Option<WorkingTreeStatus>,
    /// Everything changed in it, listed once as it is read: what reads it
    /// shares this list, however many files there are.
    files: Arc<[ChangedFile]>,
    /// The ask under way, and whether another is owed once it is answered:
    /// something happened since that it may not have seen.
    reading: Option<u64>,
    again: Option<PathBuf>,
    failure: Option<WorkFailure>,
    /// When it was last asked for, which says what to let go of.
    asked: u64,
}

/// One changed file, as a list of them shows it once however many ways it is
/// changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangedFile {
    /// Its path from the Worktree's root, as its Server spells it: what is
    /// sent back, and cleaned where it is drawn.
    pub path: String,
    pub change: WorkingTreeChange,
}

impl ChangedFile {
    /// Its path, safe to draw. Two may be drawn alike, so what names one is
    /// [`Self::path`].
    pub fn shown(&self) -> String {
        crate::issues::plain::one_line(&self.path)
    }
}

/// Everything changed in `status`, by path.
pub fn changed_files(status: &WorkingTreeStatus) -> Vec<ChangedFile> {
    let mut files = std::collections::BTreeMap::new();
    for path in &status.untracked {
        files.insert(path.clone(), WorkingTreeChange::Added);
    }
    // How it stands in the Worktree stands over how it is staged.
    for file in status.staged.iter().chain(&status.unstaged) {
        files.insert(file.path.clone(), file.change);
    }
    files
        .into_iter()
        .map(|(path, change)| ChangedFile { path, change })
        .collect()
}

/// How many commits the branch `status` is of holds that nobody else has:
/// those its upstream has not, or, of one never pushed, those its default
/// branch has not.
pub fn unpushed(status: &WorkingTreeStatus) -> u64 {
    if status.has_upstream {
        status.ahead_count
    } else {
        status.ahead_of_default_count
    }
}

/// What a branch standing as `status` says most wants done next, `open` being
/// whether it has an open pull request: what is changed is committed and
/// pushed, with a pull request opened where the branch is one to open one
/// from; what is committed is pushed; and what is pushed has a pull request
/// opened. Nothing where nothing waits to be done, or no branch is checked
/// out.
pub fn smart_action(status: &WorkingTreeStatus, open: bool) -> Option<GitStackedAction> {
    status.branch.as_ref()?;
    let changed =
        !(status.staged.is_empty() && status.unstaged.is_empty() && status.untracked.is_empty());
    if changed {
        return Some(if open || status.is_default_branch {
            GitStackedAction::CommitPush
        } else {
            GitStackedAction::CommitPushPr
        });
    }
    if unpushed(status) > 0 {
        return Some(GitStackedAction::Push);
    }
    (!open && !status.is_default_branch && status.ahead_of_default_count > 0)
        .then_some(GitStackedAction::CreatePr)
}

impl PullRequestWork {
    /// The reader stands in `place`: where it is another than they last stood
    /// in, how it stands is read, and the pull request its branch has.
    pub fn stand_in(&mut self, place: Option<Workplace>) {
        if self.place == place {
            return;
        }
        let moved = self.place.as_ref().map(|held| &held.at) != place.as_ref().map(|new| &new.at);
        self.place = place;
        if moved && let Some(place) = self.place.clone() {
            self.read_tree(&place.at, place.root.clone());
            self.read_branch(&place, false);
        }
    }

    /// Where the reader stands.
    pub fn place(&self) -> Option<&Workplace> {
        self.place.as_ref()
    }

    /// Reads how the Worktree `at`, rooted at `root`, stands now. One being
    /// read already is read again once it is answered, since what happened
    /// meanwhile may not be in the answer.
    pub fn read_tree(&mut self, at: &WorktreeAt, root: PathBuf) {
        let next = self.asked + 1;
        let held = self.trees.entry(at.clone()).or_default();
        if held.reading.is_some() {
            held.again = Some(root);
            return;
        }
        held.reading = Some(next);
        held.asked = next;
        self.ask(
            &at.origin,
            Pending::Tree(at.clone()),
            WorkRequest::WorkingTree { directory: root },
        );
        evict_oldest(&mut self.trees, TREES_KEPT, |held| held.asked);
    }

    /// Reads a Worktree again where it is one the reader has stood in, or a
    /// list shows something of.
    pub(crate) fn reread_held_tree(&mut self, at: &WorktreeAt, root: PathBuf) {
        if self.trees.contains_key(at) {
            self.read_tree(at, root);
        }
    }

    /// Reads which pull request the branch checked out in `place` has,
    /// waiting on the Forge where `refresh` and what was last read is due.
    pub(super) fn read_branch(&mut self, place: &Workplace, refresh: bool) {
        self.ask(
            &place.at.origin,
            Pending::Branch(place.at.origin.clone()),
            WorkRequest::BranchPullRequest(BranchPullRequestStatusRequest {
                directory: place.root.clone(),
                branch: None,
                refresh,
            }),
        );
    }

    pub(super) fn take_tree(
        &mut self,
        id: u64,
        at: &WorktreeAt,
        result: Result<WorkResponse, WorkFailure>,
    ) {
        let Some(held) = self
            .trees
            .get_mut(at)
            .filter(|held| held.reading == Some(id))
        else {
            return;
        };
        held.reading = None;
        let again = held.again.take();
        match result {
            Ok(WorkResponse::WorkingTree(status)) => {
                let known = status.pull_request.clone();
                held.failure = None;
                held.files = changed_files(&status).into();
                held.status = Some(*status);
                if let Some(known) = known {
                    self.take_branch_status(&at.origin, known);
                }
            }
            // What was last read stands, the failure beside it.
            Err(failure) => held.failure = Some(failure),
            Ok(_) => {}
        }
        if let Some(root) = again {
            self.read_tree(at, root);
        }
        self.settle_drafts(id, at);
    }

    /// Takes in which pull request a branch of `origin`'s has, as its Server
    /// answered or announced it, unless something read later is held.
    pub fn take_branch_status(&mut self, origin: &Outlook, status: BranchPullRequestStatus) {
        let key = (
            origin.clone(),
            status.repository_id.clone(),
            status.branch.clone(),
        );
        if self
            .branches
            .get(&key)
            .is_some_and(|held| held.checked_at > status.checked_at)
        {
            return;
        }
        self.branches.insert(key, status);
        evict_oldest(&mut self.branches, BRANCHES_KEPT, |held| held.checked_at.0);
    }

    /// How the Worktree `at` stands, as last read.
    pub fn tree(&self, at: &WorktreeAt) -> Option<&WorkingTreeStatus> {
        self.trees.get(at)?.status.as_ref()
    }

    /// Everything changed in the Worktree `at`, as last read: nothing where it
    /// has not been.
    pub(super) fn files(&self, at: &WorktreeAt) -> Arc<[ChangedFile]> {
        self.trees
            .get(at)
            .map(|held| held.files.clone())
            .unwrap_or_default()
    }

    /// Why it could not be read, where it last could not.
    pub(super) fn tree_failure(&self, at: &WorktreeAt) -> Option<&WorkFailure> {
        self.trees.get(at)?.failure.as_ref()
    }

    /// Which pull request `branch` of `repository` on `origin` has, as last
    /// read.
    pub fn branch_status(
        &self,
        origin: &Outlook,
        repository: &RepositoryId,
        branch: &str,
    ) -> Option<&BranchPullRequestStatus> {
        self.branches
            .get(&(origin.clone(), repository.clone(), branch.to_owned()))
    }

    /// The pull request the branch checked out in the Worktree `at` has.
    pub fn branch_pull_request(
        &self,
        at: &WorktreeAt,
    ) -> Option<&shaman_protocol::BranchPullRequest> {
        let tree = self.tree(at)?;
        self.branch_status(&at.origin, &tree.repository_id, tree.branch.as_deref()?)?
            .pull_request
            .as_ref()
    }

    pub(super) fn has_open_pull_request(&self, at: &WorktreeAt) -> bool {
        self.branch_pull_request(at)
            .is_some_and(|held| held.snapshot.state == PullRequestState::Open)
    }

    /// What the Worktree `at` most wants done next.
    pub fn smart_action(&self, at: &WorktreeAt) -> Option<GitStackedAction> {
        smart_action(self.tree(at)?, self.has_open_pull_request(at))
    }

    /// How many commits its branch holds that nobody else has, where any.
    pub fn unpushed(&self, at: &WorktreeAt) -> Option<u64> {
        self.tree(at).map(unpushed).filter(|count| *count > 0)
    }

    pub(super) fn forget_owed_trees(&mut self) {
        for held in self.trees.values_mut() {
            held.reading = None;
            held.again = None;
        }
    }
}
