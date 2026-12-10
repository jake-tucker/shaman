//! A stacked git action as Git does it. A branch is made and files are staged
//! under the Repository's mutation guard, which the caller holds; a commit and
//! a push run the user's hooks, and perhaps a network, so each runs outside
//! it.
use super::{
    hooked::{Stopped, Watched},
    pull_requests::{BASE_BRANCH, default_branch, no_option, short_name},
    *,
};
use crate::source_control::{
    ActionStanding, BranchActions, BranchChanges, ChangeBudget, CommitChanges, HookWatch,
    MadeCommit, MadePush, PullRequestTemplate, PushRoute, StagedCommit, naming,
    without_credentials,
};
use std::ffi::OsStr;

/// What Git is run with where the words it prints are read for what they
/// mean, its hooks' own text still read as UTF-8: macOS has no `C.UTF-8` to
/// name, and there its one English locale says the same.
const SPEAKS_PLAINLY: [(&str, &str); 2] = [
    (
        "LC_ALL",
        if cfg!(target_os = "macos") {
            "en_US.UTF-8"
        } else {
            "C.UTF-8"
        },
    ),
    ("LANGUAGE", ""),
];

/// The most of a listing of changed files that is read, unless told otherwise.
pub(super) const LISTING_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn failed(why: impl Into<String>) -> GitActionError {
    GitActionError::new(GitActionErrorKind::GitFailed, why)
}

pub(super) fn refused(kind: GitActionErrorKind, why: impl Into<String>) -> GitActionError {
    GitActionError::new(kind, why)
}

/// What is said where the Worktree is no longer where an action left it.
const MOVED: &str = "the worktree moved to another commit or branch meanwhile; try again";

/// How many commits back from where a branch stands the one just made on it is
/// looked for: others may have been made on it since.
const COMMITS_SINCE: &str = "--max-count=1000";

/// Why `watched` was stopped before it ended, where it was, and what it left
/// in other Gits' way.
fn stopped(watched: &Watched, doing: &str) -> Option<GitActionError> {
    let (kind, mut why) = match watched.stopped? {
        Stopped::Cancelled => (
            GitActionErrorKind::Cancelled,
            format!("the {doing} was cancelled"),
        ),
        Stopped::TimedOut => (
            GitActionErrorKind::TimedOut,
            format!("the {doing} took too long and was stopped"),
        ),
    };
    if !watched.locks_left.is_empty() {
        // Which Git made it is not known: a hook may have run one, and so may
        // anyone else since.
        let left = watched
            .locks_left
            .iter()
            .map(|lock| lock.display().to_string())
            .collect::<Vec<_>>()
            .join(" and ");
        why.push_str(&format!(
            ", leaving {left}, which keeps Git from working here: delete it once no other Git \
             is running in this repository"
        ));
    }
    Some(refused(kind, why))
}

/// `names`, each ended by a NUL, as Git reads a list of paths.
pub(super) fn path_list<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut list = Vec::new();
    for name in names {
        list.extend_from_slice(name);
        list.push(0);
    }
    list
}

/// The names in `bytes`, each ended by a NUL.
pub(super) fn names_of(bytes: &[u8]) -> Vec<Vec<u8>> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// The subject Git gives a commit made with `message`: its first paragraph,
/// on one line.
fn subject_of(message: &str) -> String {
    message
        .trim_start()
        .lines()
        .map(str::trim_end)
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A commit read to tell whether it is the one just made.
struct ReadCommit {
    sha: String,
    tree: String,
    parent: Option<String>,
    subject: String,
}

fn read_commits(told: &str) -> Vec<ReadCommit> {
    told.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\u{1f}').map(str::to_owned);
            let (sha, tree, parents) = (fields.next()?, fields.next()?, fields.next()?);
            Some(ReadCommit {
                sha,
                tree,
                parent: parents.split_whitespace().next().map(str::to_owned),
                subject: fields.next()?,
            })
        })
        .collect()
}

impl GitSourceControl {
    /// The files the index `environment` names stages, against `HEAD`, and
    /// whether those are all of them: there may be more than are read.
    async fn staged_files(
        &self,
        root: &Path,
        environment: &[(&str, &OsStr)],
    ) -> Result<(Vec<Vec<u8>>, bool), String> {
        let args = ["diff-index", "--cached", "--name-only", "-z", "HEAD", "--"];
        self.captured(root, &args, None, environment, self.listing_bytes)
            .await
            .map(|listed| (names_of(listed.whole_fields()), !listed.cut))
    }

    async fn checked_out_branch(&self, root: &Path) -> Result<Option<String>, String> {
        self.text(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
    }

    /// Refuses where the Worktree is no longer on `branch`, standing at
    /// `head`.
    async fn still_on(
        &self,
        root: &Path,
        branch: Option<&str>,
        head: Option<&str>,
    ) -> Result<(), GitActionError> {
        let on = self.checked_out_branch(root).await.map_err(failed)?;
        let at = self.commit_of(root, "HEAD").await.map_err(failed)?;
        if on.as_deref() == branch && at.as_deref() == head {
            Ok(())
        } else {
            Err(refused(GitActionErrorKind::WorktreeMoved, MOVED))
        }
    }

    /// Whether files are left in conflict, and whether a merge or a
    /// cherry-pick waits to be concluded by a commit.
    async fn unsettled(&self, root: &Path) -> Result<(bool, bool), String> {
        let unmerged = self
            .captured(root, &["ls-files", "--unmerged", "-z"], None, &[], 1)
            .await?;
        let mut concluding = false;
        for pending in ["MERGE_HEAD", "CHERRY_PICK_HEAD"] {
            concluding |= self.commit_of(root, pending).await?.is_some();
        }
        Ok((!unmerged.bytes.is_empty(), concluding))
    }

    /// A copy of the Repository's index in `directory`, with the stat
    /// information it has, so that staging there reads no file it need not.
    pub(super) async fn copied_index(
        &self,
        root: &Path,
        directory: &Path,
    ) -> Result<PathBuf, String> {
        let index = directory.join("index");
        let own = self
            .text(
                root,
                &["rev-parse", "--path-format=absolute", "--git-path", "index"],
            )
            .await?;
        if let Some(own) = own
            && let Err(error) = tokio::fs::copy(&own, &index).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("the index could not be read: {error}"));
        }
        Ok(index)
    }

    /// Has `index` hold what `HEAD` does and nothing more, or nothing at all
    /// where there is no commit yet.
    pub(super) async fn empty_index(
        &self,
        root: &Path,
        index: &Path,
        born: bool,
    ) -> Result<(), String> {
        let read: &[&str] = if born {
            &["read-tree", "--reset", "HEAD"]
        } else {
            &["read-tree", "--empty"]
        };
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        self.captured(root, read, None, &environment, LISTING_BYTES)
            .await
            .map(drop)
    }

    /// Stages everything changed, or `paths` alone, in `index`.
    async fn stage(
        &self,
        root: &Path,
        index: &Path,
        paths: Option<&[String]>,
    ) -> Result<(), GitActionError> {
        let environment = [
            ("GIT_LITERAL_PATHSPECS", OsStr::new("1")),
            ("GIT_INDEX_FILE", index.as_os_str()),
        ];
        let Some(paths) = paths else {
            return self
                .captured(root, &["add", "--all"], None, &environment, LISTING_BYTES)
                .await
                .map(drop)
                .map_err(failed);
        };
        let unnamed = |path: &String| path.is_empty() || path.contains('\0');
        if paths.is_empty() || paths.iter().any(unnamed) {
            return Err(refused(
                GitActionErrorKind::InvalidRequest,
                "no file was named to commit",
            ));
        }
        let args = [
            "add",
            "--all",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let list = path_list(paths.iter().map(String::as_bytes));
        self.captured(root, &args, Some(&list), &environment, LISTING_BYTES)
            .await
            .map(drop)
            .map_err(|why| {
                refused(
                    GitActionErrorKind::InvalidRequest,
                    format!("the files named could not be staged: {why}"),
                )
            })
    }

    /// Runs the commit itself, and judges what came of it. Where `HEAD` stands
    /// is looked at just before, by whoever calls this.
    async fn commit_as_it_stands(
        &self,
        root: &Path,
        staged: &StagedCommit,
        message: &str,
        watch: &HookWatch<'_>,
    ) -> Result<MadeCommit, GitActionError> {
        let environment = [("GIT_INDEX_FILE", staged.index.as_os_str())];
        let watched = self
            .run_watched(
                root,
                &["commit", "--quiet", "--file=-"],
                Some(message.as_bytes()),
                &environment,
                watch,
            )
            .await
            .map_err(failed)?;
        if let Some(made) = self.made(root, staged, message, watched.success).await {
            return self.made_where_meant(root, staged, made).await;
        }
        if let Some(stopped) = stopped(&watched, "commit") {
            return Err(stopped);
        }
        if let Some((hook, code)) = &watched.failed_hook {
            return Err(refused(
                GitActionErrorKind::HookFailed,
                format!("the {hook} hook refused the commit, ending with code {code}"),
            ));
        }
        // Git will not move a branch that moved as its hooks ran.
        self.still_on(root, staged.branch.as_deref(), staged.parent.as_deref())
            .await?;
        // A hook may have put back all there was to commit.
        let emptied = staged.parent.is_some()
            && self
                .staged_files(root, &environment)
                .await
                .is_ok_and(|(files, whole)| files.is_empty() && whole);
        if emptied {
            return Err(refused(
                GitActionErrorKind::NothingToCommit,
                "there is nothing to commit",
            ));
        }
        Err(failed(if watched.said.is_empty() {
            "Git made no commit and did not say why".to_owned()
        } else {
            watched.said
        }))
    }

    /// The commit of `staged` just made, where one was. Asked of the branch,
    /// not of Git's word: one stopped as its last hook ran has made its commit
    /// all the same.
    ///
    /// It is the one standing on what it was staged against, whatever stands
    /// on it since, a commit its own hook made among them. Only where that one
    /// shows nothing of `staged`, and another does, was it somebody else's,
    /// made in the moment before Git looked.
    async fn made(
        &self,
        root: &Path,
        staged: &StagedCommit,
        message: &str,
        succeeded: bool,
    ) -> Option<ReadCommit> {
        if self.commit_of(root, "HEAD").await.ok()? == staged.parent {
            return None;
        }
        let before = staged.parent.as_ref().map(|parent| format!("^{parent}"));
        let mut args = vec![
            "log",
            "--no-color",
            "--no-show-signature",
            COMMITS_SINCE,
            "--format=%H%x1f%T%x1f%P%x1f%s",
            "HEAD",
        ];
        args.extend(before.as_deref());
        args.push("--");
        let told = self.text(root, &args).await.ok().flatten()?;
        let mut commits = read_commits(&told);
        // Hooks may have staged more before it was made, and since.
        let holds = self.tree_of(root, &staged.index).await;
        let unchanged = match &staged.parent {
            Some(parent) => {
                let tree = format!("{parent}^{{tree}}");
                let args = ["rev-parse", "--verify", "--quiet", &tree];
                self.text(root, &args).await.ok().flatten()
            }
            None => None,
        };
        // Every commit that changes nothing has the same tree.
        let of = |tree: &Option<String>, commit: &ReadCommit| {
            tree.as_ref() == Some(&commit.tree) && unchanged.as_ref() != Some(&commit.tree)
        };
        let subject = subject_of(message);
        let says = |commit: &ReadCommit| commit.subject == subject;
        let on_it = commits
            .iter()
            .position(|commit| commit.parent == staged.parent);
        let known = on_it.filter(|at| {
            let commit = &commits[*at];
            says(commit) || of(&staged.tree, commit) || of(&holds, commit)
        });
        let at = known
            .or_else(|| {
                commits.iter().rposition(|commit| {
                    commit.parent != staged.parent
                        && (of(&staged.tree, commit)
                            || says(commit) && (succeeded || of(&holds, commit)))
                })
            })
            .or_else(|| {
                let landed = succeeded || commits.iter().any(|commit| of(&holds, commit));
                on_it.filter(|_| landed)
            })?;
        Some(commits.swap_remove(at))
    }

    /// The tree a commit of what `index` stages would have.
    async fn tree_of(&self, root: &Path, index: &Path) -> Option<String> {
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        self.captured(root, &["write-tree"], None, &environment, 128)
            .await
            .ok()
            .map(|tree| String::from_utf8_lossy(&tree.bytes).trim().to_owned())
    }

    /// Adds to `changed` every file that differs from the commit `from`, or
    /// from nothing, to `to`, answering whether that was all of them: there
    /// may be more than are read.
    async fn changed_between(
        &self,
        root: &Path,
        from: Option<&str>,
        to: &str,
        changed: &mut Vec<Vec<u8>>,
    ) -> Result<bool, String> {
        let args = match from {
            Some(from) => vec!["diff-tree", "-r", "--name-only", "-z", from, to],
            None => vec!["ls-tree", "-r", "--name-only", "--full-tree", "-z", to],
        };
        let listed = self
            .captured(root, &args, None, &[], self.listing_bytes)
            .await?;
        changed.extend(names_of(listed.whole_fields()));
        Ok(!listed.cut)
    }

    /// `made`, where it stands on the commit it was staged against. On any
    /// other it holds none of what that one changed, and so undoes it: somebody
    /// committed in the moment between the last look and Git's own. It is taken
    /// back, unless the branch has moved on again.
    async fn made_where_meant(
        &self,
        root: &Path,
        staged: &StagedCommit,
        made: ReadCommit,
    ) -> Result<MadeCommit, GitActionError> {
        if made.parent == staged.parent {
            return Ok(MadeCommit {
                sha: made.sha,
                subject: made.subject,
            });
        }
        let taken_back = match &made.parent {
            Some(parent) => {
                let args = [
                    "update-ref",
                    "-m",
                    "reset: a commit staged against an earlier one",
                    "HEAD",
                    parent,
                    &made.sha,
                ];
                self.mutate(root, &args).await
            }
            None => Err("it has no commit before it".to_owned()),
        };
        Err(match taken_back {
            Ok(()) => refused(GitActionErrorKind::WorktreeMoved, MOVED),
            Err(why) => refused(
                GitActionErrorKind::WorktreeMoved,
                format!(
                    "somebody else committed at the same moment, and commit {} undoes what they \
                     did; it could not be taken back ({why}), so revert it",
                    made.sha
                ),
            ),
        })
    }
}

#[async_trait]
impl BranchActions for GitSourceControl {
    async fn action_standing(&self, root: &Path) -> Result<ActionStanding, GitActionError> {
        let listed = self.listed_refs(root).await.map_err(failed)?;
        let branch = self.checked_out_branch(root).await.map_err(failed)?;
        let recorded_base = match &branch {
            Some(branch) => self
                .branch_settings(root)
                .await
                .map_err(failed)?
                .remove(branch)
                .and_then(|settings| settings.base_branch),
            None => None,
        };
        let (conflicted, concluding) = self.unsettled(root).await.map_err(failed)?;
        Ok(ActionStanding {
            branch,
            head: self.commit_of(root, "HEAD").await.map_err(failed)?,
            recorded_base,
            default_branch: default_branch(&listed).map(|default| short_name(&default).to_owned()),
            conflicted,
            concluding,
        })
    }

    async fn check_branch_name(&self, root: &Path, branch: &str) -> Result<(), GitActionError> {
        let reference = format!("refs/heads/{branch}");
        let sound = no_option(branch)
            && !branch.contains('\0')
            && self
                .command(root, &["check-ref-format", &reference])
                .await
                .map_err(failed)?
                .status
                .success();
        if sound {
            return Ok(());
        }
        Err(refused(
            GitActionErrorKind::InvalidRequest,
            format!("{branch:?} is no name a branch may have"),
        ))
    }

    async fn changes_to_commit(
        &self,
        root: &Path,
        paths: Option<&[String]>,
        budget: ChangeBudget,
    ) -> Result<CommitChanges, GitActionError> {
        self.changes_read_apart(root, paths, budget).await
    }

    async fn make_branch(
        &self,
        root: &Path,
        standing: &ActionStanding,
        fragment: &str,
        base: Option<&str>,
    ) -> Result<String, GitActionError> {
        self.still_on(root, standing.branch.as_deref(), standing.head.as_deref())
            .await?;
        if let Some(base) = base {
            self.check_branch_name(root, base).await?;
        }
        // One already published by a name is someone's to push to, so it holds
        // the name as much as a branch here does.
        let taken = self
            .listed_refs(root)
            .await
            .map_err(failed)?
            .into_iter()
            .filter_map(|reference| {
                let name = reference.name.as_str();
                name.strip_prefix("refs/heads/")
                    .or_else(|| {
                        name.strip_prefix("refs/remotes/")
                            .and_then(|name| name.split_once('/'))
                            .map(|(_, branch)| branch)
                    })
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        let branch = naming::numbered(fragment)
            .map(|name| branches::managed_branch(&taken, &name))
            .find(|branch| branches::branch_available(&taken, branch))
            .ok_or_else(|| failed("no free name is left for the new branch"))?;
        // No file changes, so nothing is checked out: the branch is made where
        // the Worktree stands, and `HEAD` is said to be on it. Git runs a
        // `post-checkout` hook for a checkout alone, so none runs for this.
        if let Some(head) = &standing.head {
            self.mutate(root, &["branch", "--no-track", "--", &branch, head])
                .await
                .map_err(failed)?;
        }
        let switched = format!(
            "checkout: moving from {} to {branch}",
            standing.branch.as_deref().unwrap_or("HEAD")
        );
        let reference = format!("refs/heads/{branch}");
        if let Err(why) = self
            .mutate(root, &["symbolic-ref", "-m", &switched, "HEAD", &reference])
            .await
        {
            if standing.head.is_some() {
                let _ = self
                    .mutate(root, &["branch", "--quiet", "-D", "--", &branch])
                    .await;
            }
            return Err(failed(why));
        }
        if let Some(base) = base {
            let key = format!("branch.{branch}.{BASE_BRANCH}");
            if let Err(why) = self.configure(root, &key, base).await {
                tracing::warn!("the branch a new one was made from was not recorded: {why}");
            }
        }
        Ok(branch)
    }

    async fn stage_for_commit(
        &self,
        root: &Path,
        standing: &ActionStanding,
        paths: Option<&[String]>,
    ) -> Result<StagedCommit, GitActionError> {
        let (branch, head) = (standing.branch.as_deref(), standing.head.as_deref());
        self.still_on(root, branch, head).await?;
        let unsettled = self.unsettled(root).await.map_err(failed)?;
        if unsettled != (standing.conflicted, standing.concluding) {
            return Err(refused(GitActionErrorKind::WorktreeMoved, MOVED));
        }
        let directory = tempfile::Builder::new()
            .prefix("shaman-index-")
            .tempdir()
            .map_err(|error| failed(format!("the files could not be staged: {error}")))?;
        let index = self
            .copied_index(root, directory.path())
            .await
            .map_err(failed)?;
        let born = head.is_some();
        // Everything takes in what is staged already, a file Git ignores that
        // was staged on purpose among it; files named are staged alone.
        if paths.is_some() {
            self.empty_index(root, &index, born).await.map_err(failed)?;
        }
        self.stage(root, &index, paths).await?;
        let ((files, all_listed), (staged_before, all_before)) = if born {
            let environment = [("GIT_INDEX_FILE", index.as_os_str())];
            (
                self.staged_files(root, &environment)
                    .await
                    .map_err(failed)?,
                self.staged_files(root, &[]).await.map_err(failed)?,
            )
        } else {
            ((Vec::new(), true), (Vec::new(), true))
        };
        // A merge that changes nothing is concluded all the same.
        if born && files.is_empty() && all_listed && !standing.concluding {
            return Err(refused(
                GitActionErrorKind::NothingToCommit,
                "there is nothing to commit",
            ));
        }
        // Staging a large change takes a while, for a Git no one here holds
        // back to commit in.
        self.still_on(root, branch, head).await?;
        let (files, staged_aside) = if paths.is_some() {
            let aside = if staged_before.is_empty() && all_before {
                Some(Vec::new())
            } else {
                (all_listed && all_before).then(|| {
                    staged_before
                        .into_iter()
                        .filter(|file| !files.contains(file))
                        .collect()
                })
            };
            (all_listed.then_some(files), aside)
        } else {
            // One staged and then put back is none of the commit, and is no
            // longer to be staged either.
            let mut all = files;
            all.extend(staged_before);
            all.sort();
            all.dedup();
            ((all_listed && all_before).then_some(all), Some(Vec::new()))
        };
        let tree = self.tree_of(root, &index).await;
        Ok(StagedCommit {
            _directory: directory,
            index,
            branch: standing.branch.clone(),
            parent: standing.head.clone(),
            tree,
            files,
            staged_aside,
        })
    }

    async fn commit(
        &self,
        root: &Path,
        staged: &StagedCommit,
        message: &str,
        watch: &HookWatch<'_>,
    ) -> Result<MadeCommit, GitActionError> {
        self.still_on(root, staged.branch.as_deref(), staged.parent.as_deref())
            .await?;
        self.commit_as_it_stands(root, staged, message, watch).await
    }

    async fn follow_commit(
        &self,
        root: &Path,
        staged: &StagedCommit,
        made: &MadeCommit,
    ) -> Result<(), String> {
        let mut changed = Vec::new();
        let mut whole = self
            .changed_between(root, staged.parent.as_deref(), &made.sha, &mut changed)
            .await?;
        // A hook that commits once this is made does so from the very index it
        // was staged in, and the Repository's own has heard of neither.
        let tip = self.commit_of(root, "HEAD").await?;
        if let Some(tip) = tip.filter(|tip| *tip != made.sha) {
            let args = ["merge-base", "--is-ancestor", &made.sha, &tip];
            if self.command(root, &args).await?.status.success() {
                whole &= self
                    .changed_between(root, Some(&made.sha), &tip, &mut changed)
                    .await?;
            }
        }
        let mut args = vec!["reset", "--quiet"];
        let list = match (&staged.files, &staged.staged_aside) {
            (Some(files), Some(aside)) if whole => {
                // A hook may have added files of its own to the commit. One
                // the user had staged, and did not ask for, stays staged as it
                // was.
                changed.retain(|file| !aside.contains(file));
                changed.extend(files.iter().cloned());
                changed.sort();
                changed.dedup();
                if changed.is_empty() {
                    return Ok(());
                }
                args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
                Some(path_list(changed.iter().map(Vec::as_slice)))
            }
            // Too many to name each, and nothing staged besides to keep.
            (_, Some(aside)) if aside.is_empty() => {
                args.extend(["--", "."]);
                None
            }
            _ => {
                return Err(
                    "it changes more files than are read, beside others that were staged"
                        .to_owned(),
                );
            }
        };
        let literal = [("GIT_LITERAL_PATHSPECS", OsStr::new("1"))];
        // Another Git may hold the index for a moment.
        let mut wait = Duration::from_millis(25);
        loop {
            match self
                .captured(root, &args, list.as_deref(), &literal, LISTING_BYTES)
                .await
            {
                Ok(_) => return Ok(()),
                Err(_) if wait < Duration::from_millis(500) => {
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                Err(why) => return Err(why),
            }
        }
    }

    async fn push_route(&self, root: &Path, branch: &str) -> Result<PushRoute, GitActionError> {
        let settings = self
            .branch_settings(root)
            .await
            .map_err(failed)?
            .remove(branch)
            .unwrap_or_default();
        let tracked = settings.remote.clone().filter(|remote| remote != ".");
        if settings.pull_request.is_some() && tracked.is_none() && settings.push_remote.is_none() {
            return Err(refused(
                GitActionErrorKind::NotPushable,
                "the pull request's author does not let anyone here push to it",
            ));
        }
        let remotes = self
            .list_remotes(root)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|remote| remote.name)
            .collect::<Vec<_>>();
        let push_default = self
            .text(root, &["config", "--get", "remote.pushDefault"])
            .await
            .map_err(failed)?;
        let remote = settings
            .push_remote
            .clone()
            .or(push_default)
            .or(tracked.clone())
            .or_else(|| remotes.iter().find(|name| *name == "origin").cloned())
            .or_else(|| match remotes.as_slice() {
                [only] => Some(only.clone()),
                _ => None,
            })
            .ok_or_else(|| {
                refused(
                    GitActionErrorKind::NotPushable,
                    "the repository has no remote to push to",
                )
            })?;
        if !no_option(&remote) {
            return Err(failed(format!("{remote:?} is no remote Git can push to")));
        }
        // A branch made from another may track that one, which a push from it
        // is not meant for: it goes where it tracks only by its own name, or
        // by the one the pull request it was checked out for has.
        let its_own = settings
            .merge
            .as_deref()
            .and_then(|merge| merge.strip_prefix("refs/heads/"))
            .filter(|merged| {
                let of_its_pull_request = settings
                    .pull_request
                    .is_some_and(|number| branch.starts_with(&format!("pr/{number}-{merged}")));
                (tracked.as_ref() == Some(&remote) && *merged == branch) || of_its_pull_request
            });
        let target = its_own.unwrap_or(branch).to_owned();
        let named = remotes.contains(&remote);
        let known_at = if named {
            self.commit_of(root, &format!("refs/remotes/{remote}/{target}"))
                .await
                .map_err(failed)?
        } else {
            None
        };
        Ok(PushRoute {
            known_at,
            set_upstream: named && its_own.is_none() && settings.push_remote.is_none(),
            branch: target,
            remote,
        })
    }

    async fn push(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError> {
        let reference = format!("refs/heads/{branch}");
        let target = format!("refs/heads/{}", route.branch);
        let sha = self
            .commit_of(root, &reference)
            .await
            .map_err(failed)?
            .ok_or_else(|| {
                refused(
                    GitActionErrorKind::InvalidRequest,
                    "the branch has no commit to push",
                )
            })?;
        let refspec = format!("{reference}:{target}");
        let mut args = cloning::NO_COMMAND_TRANSPORT.to_vec();
        args.extend(["push", "--porcelain"]);
        args.extend(route.set_upstream.then_some("--set-upstream"));
        args.extend(["--", &route.remote, &refspec]);
        let ssh = self.unasking_ssh(root).await;
        let environment = cloning::unasking_environment(ssh.as_deref())
            .into_iter()
            .chain(SPEAKS_PLAINLY)
            .map(|(name, value)| (name, OsStr::new(value)))
            .collect::<Vec<_>>();
        let watched = self
            .run_watched(root, &args, None, &environment, watch)
            .await
            .map_err(failed)?;
        // `<flag>\t<from>:<to>\t<summary>`, one line for each ref.
        let told = watched.stdout.lines().rev().find_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let flag = fields.next()?;
            let (_, to) = fields.next()?.split_once(':')?;
            (to == target).then(|| (flag, fields.next().unwrap_or_default()))
        });
        if watched.success {
            return Ok(MadePush {
                sha,
                up_to_date: told.is_some_and(|(flag, _)| flag == "="),
            });
        }
        if let Some(stopped) = stopped(&watched, "push") {
            // Stopped as it was done, perhaps: the remote has said so then.
            let tracking = format!("refs/remotes/{}/{}", route.remote, route.branch);
            let known_at = self.commit_of(root, &tracking).await.ok().flatten();
            if known_at.as_ref() == Some(&sha) && route.known_at != known_at {
                return Ok(MadePush {
                    sha,
                    up_to_date: false,
                });
            }
            return Err(stopped);
        }
        if let Some((hook, code)) = &watched.failed_hook {
            return Err(refused(
                GitActionErrorKind::HookFailed,
                format!("the {hook} hook refused the push, ending with code {code}"),
            ));
        }
        if let Some((_, why)) = told.filter(|(flag, _)| *flag == "!") {
            let behind = ["non-fast-forward", "fetch first", "stale info"]
                .iter()
                .any(|said| why.contains(said));
            return Err(refused(
                GitActionErrorKind::PushRejected,
                if behind {
                    format!(
                        "{} on {} has commits this branch does not; bring them in and push again",
                        route.branch,
                        without_credentials(&route.remote)
                    )
                } else {
                    format!("the remote refused the push: {why}")
                },
            ));
        }
        Err(failed(if watched.said.is_empty() {
            "Git did not push and did not say why".to_owned()
        } else {
            watched.said
        }))
    }
    async fn branch_changes(
        &self,
        root: &Path,
        base: &str,
        budget: ChangeBudget,
    ) -> Result<BranchChanges, GitActionError> {
        self.branch_changes_since(root, base, budget).await
    }

    async fn recent_subjects(&self, root: &Path, most: usize) -> Result<Vec<String>, String> {
        self.recent_subjects_of(root, most).await
    }

    async fn pull_request_template(
        &self,
        root: &Path,
        base: Option<&str>,
    ) -> Option<PullRequestTemplate> {
        self.template_for(root, base).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commits_subject_is_its_first_paragraph() {
        assert_eq!(subject_of("\nFix it  \n\nBecause."), "Fix it");
        assert_eq!(subject_of("Fix\nit\n\nBecause."), "Fix it");
    }

    /// A commit Git made on a branch that had just moved holds none of what
    /// moved it, and is taken back rather than left to undo it. Git reads where
    /// the branch stands a moment after it is last looked at here, which
    /// running the commit alone stands in for.
    #[tokio::test]
    async fn a_commit_made_on_a_branch_that_had_just_moved_is_taken_back() {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::paths::canonical(directory.path()).unwrap();
        let configuration = root.join("configuration");
        std::fs::write(
            &configuration,
            "[user]\nname = T\nemail = t@example.invalid\n[core]\nautocrlf = false\n\
             [commit]\ngpgsign = false\n[init]\ndefaultBranch = main\n",
        )
        .unwrap();
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        let git = GitSourceControl::default().with_configuration_file(configuration);
        let write = |file: &str, text: &str| std::fs::write(main.join(file), text).unwrap();
        let commit_all = async |subject: &str| {
            git.mutate(&main, &["add", "--all"]).await.unwrap();
            git.mutate(&main, &["commit", "--quiet", "-m", subject])
                .await
                .unwrap();
            git.commit_of(&main, "HEAD").await.unwrap().unwrap()
        };
        git.mutate(&main, &["init", "--quiet"]).await.unwrap();
        write("a.txt", "a\n");
        commit_all("begin").await;
        write("a.txt", "ours\n");
        let standing = git.action_standing(&main).await.unwrap();
        let only = ["a.txt".to_owned()];
        let staged = git
            .stage_for_commit(&main, &standing, Some(&only))
            .await
            .unwrap();
        write("a.txt", "a\n");
        write("b.txt", "theirs\n");
        let theirs = commit_all("theirs").await;

        let (_canceller, cancellation) = crate::source_control::Canceller::new();
        let watch = HookWatch {
            timeout: Duration::from_secs(30),
            grace: Duration::ZERO,
            cancellation,
            tell: &|_| {},
        };
        for refused in [
            git.commit_as_it_stands(&main, &staged, "ours", &watch)
                .await,
            git.commit(&main, &staged, "ours", &watch).await,
        ] {
            assert_eq!(refused.unwrap_err().kind, GitActionErrorKind::WorktreeMoved);
            assert_eq!(
                git.commit_of(&main, "HEAD").await.unwrap().as_ref(),
                Some(&theirs)
            );
        }
    }
}
