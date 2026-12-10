//! What source control answers of a Worktree for its branch's pull request
//! (ADR-0109): the Repository's remotes, the Worktree's local status, and a
//! pull request's head fetched and checked out. All of it is local Git state:
//! nothing here asks a Forge anything, and Checkout State stays as it is.

use std::path::PathBuf;

use crate::protocol::WorkingTreeFile;

/// One remote of a Repository: its name, and its URL as configured — before
/// any `insteadOf` rewriting — with any credential it carries put out of
/// sight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRemote {
    pub name: String,
    pub url: String,
}

/// A Worktree's local status: its branch, what is changed, staged and
/// untracked, and how its branch stands against its upstream and its
/// Repository's default branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalWorkingTreeStatus {
    /// The branch checked out, or none where `HEAD` is detached.
    pub branch: Option<String>,
    /// The commit `HEAD` stands at, or none in a Repository with none.
    pub head_sha: Option<String>,
    pub staged: Vec<WorkingTreeFile>,
    pub unstaged: Vec<WorkingTreeFile>,
    pub untracked: Vec<String>,
    /// The upstream the branch tracks, as `origin/feature`.
    pub upstream_ref: Option<String>,
    pub ahead_count: u64,
    pub behind_count: u64,
    /// The Repository's default branch, as a remote-tracking ref like
    /// `upstream/main` or `origin/main`, or a local branch where no remote
    /// says.
    pub default_base_branch: Option<String>,
    /// How many commits `HEAD` has that the default branch does not.
    pub ahead_of_default_count: u64,
    /// Whether the branch checked out is the default branch.
    pub is_default_branch: bool,
}

impl LocalWorkingTreeStatus {
    /// Whether a tracked file is changed, staged or not.
    pub fn has_tracked_changes(&self) -> bool {
        !self.staged.is_empty() || !self.unstaged.is_empty()
    }
}

/// Where a pull request is checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRequestCheckoutPlace {
    /// In the Worktree at this root, switching its branch.
    Local { root: PathBuf },
    /// In a Managed Worktree of its own, named from this fragment, already
    /// shaped by [`super::naming::name_fragment`] — or in the linked Worktree
    /// that has its branch already.
    Worktree { fragment: String },
}

/// Where `git push` from a pull request's branch goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRequestPush {
    /// To the head branch of the base repository, by the remote named so:
    /// the pull request's head is in the base repository itself.
    Remote { remote: String },
    /// To the head branch of a fork, by its URL, configured on the branch
    /// alone so no named remote is added for it.
    Url { url: String },
    /// Nowhere: the branch is read-only, fetched from the base repository's
    /// pull request ref alone.
    ReadOnly,
}

impl PullRequestPush {
    /// The named remote a push goes to, where it goes to one.
    pub fn remote(&self) -> Option<&String> {
        match self {
            Self::Remote { remote } => Some(remote),
            Self::Url { .. } | Self::ReadOnly => None,
        }
    }
}

/// A pull request to check out: which, fetched from where, onto which local
/// branch, and where pushes from that branch go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestCheckoutPlan {
    pub number: u64,
    /// The remote naming the pull request's base repository, which serves
    /// `refs/pull/<number>/head`.
    pub base_remote: String,
    /// The pull request's base branch, recorded as the branch's base.
    pub base_branch: String,
    /// The pull request's head branch, as named in its head repository.
    pub head_branch: String,
    /// Whether its head is in its base repository, so its head branch is
    /// the base repository's own.
    pub same_repository: bool,
    pub push: PullRequestPush,
    pub place: PullRequestCheckoutPlace,
}

/// A pull request checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestCheckedOut {
    /// The root of the Worktree it is checked out in.
    pub root: PathBuf,
    /// The local branch it is on.
    pub branch: String,
    /// Whether the branch stands at it.
    pub is_on_pr_head: bool,
    /// Whether a linked Worktree that had the branch already was reused.
    pub reused_worktree: bool,
    /// Whether what is pushed from the branch, as it is configured, goes to
    /// the pull request's head: not from one found here that tracks another.
    pub pushable: bool,
}

/// A pull request's head, fetched and not yet checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedPullRequest {
    /// The commit its head stands at.
    pub head_sha: String,
    /// Where its head stood as it was fetched or pushed here before, so
    /// commits its author has since rewritten are known to have been its own.
    pub published: Vec<String>,
}

/// What a Worktree stands on, read from its Repository's refs alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchStanding {
    /// The branch checked out, or none where `HEAD` is detached.
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    /// The upstream the branch tracks, as `origin/feature`.
    pub upstream_ref: Option<String>,
    pub is_default_branch: bool,
}

/// The pull request a local branch was checked out for: the remote naming
/// its base repository, and its number there. A fork's branch is found by
/// nothing else, since neither its name here nor `origin` says whose it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedOutPullRequest {
    pub remote: String,
    pub number: u64,
}

/// Says whether a Session works in the Worktree at a root, asked under its
/// Repository's mutation guard.
pub type WorkingIn<'a> = dyn Fn(&std::path::Path) -> bool + Send + Sync + 'a;

/// Why a pull request was not checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRequestCheckoutRefusal {
    /// A Session works in the Worktree to switch.
    Working,
    /// The Worktree to switch has tracked changes, staged or not.
    TrackedChanges,
    /// Untracked files stand where the pull request has files of its own.
    UntrackedCollision(String),
    /// The pull request's branch is checked out in the main Worktree,
    /// which a pull request is checked out in only locally.
    CheckedOutInMain { root: PathBuf },
    /// Git refused, or could not be run, as this says.
    Failed(String),
}

impl std::fmt::Display for PullRequestCheckoutRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Working => formatter.write_str(
                "a session is working in this worktree; check the pull request out in a worktree \
                 of its own, or wait for it to finish",
            ),
            Self::TrackedChanges => formatter.write_str(
                "the worktree has uncommitted changes to tracked files; commit or stash them first",
            ),
            Self::UntrackedCollision(why) => write!(
                formatter,
                "untracked files stand where the pull request has files: {why}"
            ),
            Self::CheckedOutInMain { root } => write!(
                formatter,
                "the pull request's branch is checked out in the main worktree at {}; check it \
                 out locally there instead",
                root.display()
            ),
            Self::Failed(why) => formatter.write_str(why),
        }
    }
}

/// One commit, as a log of a branch's own commits lists it: what a pull
/// request's title and description are drafted from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSummary {
    pub sha: String,
    pub subject: String,
    pub body: String,
}

/// `url`, a remote's URL naming the repository `from` (`owner/name`), with
/// that repository replaced by `to`: how a fork's URL is spelled the way its
/// base repository's remote is, over the same transport and host.
pub fn sibling_repository_url(url: &str, from: &str, to: &str) -> Option<String> {
    let trimmed = url.trim_end_matches('/');
    let (stem, suffix) = match trimmed.strip_suffix(".git") {
        Some(stem) => (stem, ".git"),
        None => (trimmed, ""),
    };
    let lowered = stem.to_ascii_lowercase();
    let from = from.to_ascii_lowercase();
    if !lowered.ends_with(&from) {
        return None;
    }
    let cut = stem.len() - from.len();
    // What stands before the repository is a separator, never a longer name.
    if !stem[..cut].ends_with(['/', ':']) {
        return None;
    }
    Some(format!("{}{to}{suffix}", &stem[..cut]))
}

/// The `owner/name` a remote's URL names, read from its path, without
/// `.git`: `git@github.com:o/r.git`, `https://github.com/o/r`, and
/// `ssh://git@host/o/r` alike.
pub fn remote_repository(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?.1
    } else {
        url.split_once(':')?.1
    };
    let path = path.split(['?', '#']).next()?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.rsplit('/');
    let name = parts.next()?;
    let owner = parts.next()?;
    (!owner.is_empty() && !name.is_empty()).then(|| format!("{owner}/{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fork_is_reached_as_its_base_is() {
        for (url, expected) in [
            (
                "https://github.com/acme/widget.git",
                Some("https://github.com/forker/widget.git"),
            ),
            (
                "git@github.com:Acme/Widget.git",
                Some("git@github.com:forker/widget.git"),
            ),
            (
                "ssh://git@github.com/acme/widget",
                Some("ssh://git@github.com/forker/widget"),
            ),
            ("https://github.com/notacme/widget.git", None),
            ("https://github.com/other/thing.git", None),
        ] {
            assert_eq!(
                sibling_repository_url(url, "acme/widget", "forker/widget").as_deref(),
                expected,
                "{url}"
            );
        }
    }

    #[test]
    fn a_remote_names_its_repository_by_its_path() {
        for (url, expected) in [
            ("git@github.com:o/r.git", Some("o/r")),
            ("https://github.com/o/r", Some("o/r")),
            ("https://x:y@github.com/o/r.git/", Some("o/r")),
            ("ssh://git@ghe.example:22/team/o/r.git", Some("o/r")),
            ("https://github.com/o", None),
            ("/srv/repo.git", None),
        ] {
            assert_eq!(remote_repository(url).as_deref(), expected, "{url}");
        }
    }
}
