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
    ActionStanding, HookWatch, MadeCommit, MadePush, PushRoute, StagedCommit, actions::StagedApart,
    naming, without_credentials,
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

/// The most of a listing of changed files that is read.
pub(super) const LISTING_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn failed(why: impl Into<String>) -> GitActionError {
    GitActionError::new(GitActionErrorKind::GitFailed, why)
}

pub(super) fn refused(kind: GitActionErrorKind, why: impl Into<String>) -> GitActionError {
    GitActionError::new(kind, why)
}

/// The index of its own a change is staged in, apart from the Repository's.
pub(super) struct ApartIndex {
    directory: tempfile::TempDir,
    pub(super) index: PathBuf,
}

/// Why `watched` was stopped before it ended, where it was.
fn stopped(watched: &Watched, doing: &str) -> Option<GitActionError> {
    Some(match watched.stopped? {
        Stopped::Cancelled => refused(
            GitActionErrorKind::Cancelled,
            format!("the {doing} was cancelled"),
        ),
        Stopped::TimedOut => refused(
            GitActionErrorKind::TimedOut,
            format!("the {doing} took too long and was stopped"),
        ),
    })
}

/// `names`, each ended by a NUL, as Git reads a list of paths.
fn path_list<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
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

impl GitSourceControl {
    /// The files the index `environment` names stages, against `HEAD`, up to
    /// `most` bytes of their names.
    async fn staged_files(
        &self,
        root: &Path,
        environment: &[(&str, &OsStr)],
        most: usize,
    ) -> Result<Vec<Vec<u8>>, String> {
        self.captured(
            root,
            &["diff-index", "--cached", "--name-only", "-z", "HEAD", "--"],
            None,
            environment,
            most,
        )
        .await
        .map(|listed| names_of(&listed.bytes))
    }

    pub(super) async fn action_standing_of(
        &self,
        root: &Path,
    ) -> Result<ActionStanding, GitActionError> {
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
        let unmerged = self
            .captured(root, &["ls-files", "--unmerged", "-z"], None, &[], 1)
            .await
            .map_err(failed)?;
        let mut concluding = false;
        for pending in ["MERGE_HEAD", "CHERRY_PICK_HEAD"] {
            concluding |= self
                .commit_of(root, pending)
                .await
                .map_err(failed)?
                .is_some();
        }
        Ok(ActionStanding {
            branch,
            head: self.commit_of(root, "HEAD").await.map_err(failed)?,
            recorded_base,
            default_branch: default_branch(&listed).map(|default| short_name(&default).to_owned()),
            conflicted: !unmerged.bytes.is_empty(),
            concluding,
        })
    }

    async fn checked_out_branch(&self, root: &Path) -> Result<Option<String>, String> {
        self.text(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
    }

    /// Refuses where the Worktree no longer stands as `standing` says.
    async fn still_stands(
        &self,
        root: &Path,
        standing: &ActionStanding,
    ) -> Result<(), GitActionError> {
        let branch = self.checked_out_branch(root).await.map_err(failed)?;
        let head = self.commit_of(root, "HEAD").await.map_err(failed)?;
        if branch == standing.branch && head == standing.head {
            Ok(())
        } else {
            Err(refused(
                GitActionErrorKind::WorktreeMoved,
                "the worktree moved to another commit or branch meanwhile; try again",
            ))
        }
    }

    pub(super) async fn make_branch_at(
        &self,
        root: &Path,
        standing: &ActionStanding,
        fragment: &str,
        base: Option<&str>,
    ) -> Result<String, GitActionError> {
        self.still_stands(root, standing).await?;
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
        // the Worktree stands, and `HEAD` is said to be on it.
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

    /// An index of its own standing at `HEAD`, or empty where that is not
    /// `born`, with the stat information of the Repository's, so that staging
    /// in it reads no file it need not.
    pub(super) async fn apart_index(&self, root: &Path, born: bool) -> Result<ApartIndex, String> {
        let directory = tempfile::Builder::new()
            .prefix("shaman-index-")
            .tempdir()
            .map_err(|error| format!("the files could not be staged: {error}"))?;
        let index = directory.path().join("index");
        let own = self
            .text(
                root,
                &["rev-parse", "--path-format=absolute", "--git-path", "index"],
            )
            .await?;
        if let Some(own) = own
            && let Err(error) = std::fs::copy(&own, &index)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("the index could not be read: {error}"));
        }
        let read: &[&str] = if born {
            &["read-tree", "--reset", "HEAD"]
        } else {
            &["read-tree", "--empty"]
        };
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        self.captured(root, read, None, &environment, LISTING_BYTES)
            .await?;
        Ok(ApartIndex { directory, index })
    }

    /// Stages everything changed, or `paths` alone, in the index `index`
    /// names, or else in the Repository's own.
    pub(super) async fn stage(
        &self,
        root: &Path,
        index: Option<&Path>,
        paths: Option<&[String]>,
    ) -> Result<(), GitActionError> {
        let mut environment = vec![("GIT_LITERAL_PATHSPECS", OsStr::new("1"))];
        environment.extend(index.map(|index| ("GIT_INDEX_FILE", index.as_os_str())));
        let Some(paths) = paths else {
            self.captured(root, &["add", "--all"], None, &environment, LISTING_BYTES)
                .await
                .map_err(failed)?;
            return Ok(());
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
            .map_err(|why| {
                refused(
                    GitActionErrorKind::InvalidRequest,
                    format!("the files named could not be staged: {why}"),
                )
            })?;
        Ok(())
    }

    pub(super) async fn stage_what_is_committed(
        &self,
        root: &Path,
        standing: &ActionStanding,
        paths: Option<&[String]>,
    ) -> Result<StagedCommit, GitActionError> {
        self.still_stands(root, standing).await?;
        let nothing = || {
            refused(
                GitActionErrorKind::NothingToCommit,
                "there is nothing to commit",
            )
        };
        let born = standing.head.is_some();
        if paths.is_none() {
            self.stage(root, None, None).await?;
            let staged = !born
                || !self
                    .staged_files(root, &[], LISTING_BYTES)
                    .await
                    .map_err(failed)?
                    .is_empty();
            if !staged {
                return Err(nothing());
            }
            return Ok(StagedCommit {
                apart: None,
                parent: standing.head.clone(),
            });
        }
        let apart = self.apart_index(root, born).await.map_err(failed)?;
        self.stage(root, Some(&apart.index), paths).await?;
        let (files, staged_before) = if born {
            let environment = [("GIT_INDEX_FILE", apart.index.as_os_str())];
            (
                self.staged_files(root, &environment, LISTING_BYTES)
                    .await
                    .map_err(failed)?,
                self.staged_files(root, &[], LISTING_BYTES)
                    .await
                    .map_err(failed)?,
            )
        } else {
            Default::default()
        };
        if born && files.is_empty() {
            return Err(nothing());
        }
        Ok(StagedCommit {
            apart: Some(StagedApart {
                files,
                staged_before,
                index: apart.index,
                _directory: apart.directory,
            }),
            parent: standing.head.clone(),
        })
    }

    pub(super) async fn commit_staged(
        &self,
        root: &Path,
        staged: StagedCommit,
        message: &str,
        watch: &HookWatch<'_>,
    ) -> Result<MadeCommit, GitActionError> {
        let environment = staged
            .apart
            .iter()
            .map(|apart| ("GIT_INDEX_FILE", apart.index.as_os_str()))
            .collect::<Vec<_>>();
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
        // Asked of the branch, not of Git's word: one stopped as its last hook
        // ran has made its commit all the same.
        let made = self
            .commit_made_on(root, staged.parent.as_deref())
            .await
            .filter(|made| watched.success || made.subject == subject_of(message));
        if let Some(made) = made {
            if let Some(apart) = &staged.apart {
                self.follow_commit(root, apart, &made, staged.parent.as_deref())
                    .await;
            }
            return Ok(made);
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
        // A hook may have put back all there was to commit.
        let emptied = staged.parent.is_some()
            && self
                .staged_files(root, &environment, LISTING_BYTES)
                .await
                .is_ok_and(|files| files.is_empty());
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

    /// The commit `HEAD` stands at, where it was made on `parent`.
    async fn commit_made_on(&self, root: &Path, parent: Option<&str>) -> Option<MadeCommit> {
        let sha = self.commit_of(root, "HEAD").await.ok().flatten()?;
        if Some(sha.as_str()) == parent {
            return None;
        }
        let args = [
            "log",
            "--no-color",
            "--no-show-signature",
            "--max-count=1",
            "--format=%P%x1f%s",
            "--end-of-options",
            &sha,
        ];
        let told = self.text(root, &args).await.ok().flatten()?;
        let (parents, subject) = told.split_once('\u{1f}')?;
        (parents.split(' ').find(|parent| !parent.is_empty()) == parent).then(|| MadeCommit {
            subject: subject.to_owned(),
            sha,
        })
    }

    /// Has the Repository's own index hold what was just committed apart from
    /// it, for each file that commit holds, and leaves whatever else is
    /// staged there as it was. The commit stands whatever becomes of this.
    async fn follow_commit(
        &self,
        root: &Path,
        apart: &StagedApart,
        made: &MadeCommit,
        parent: Option<&str>,
    ) {
        let args: Vec<&str> = match parent {
            Some(parent) => vec!["diff-tree", "-r", "--name-only", "-z", parent, &made.sha],
            None => vec![
                "ls-tree",
                "-r",
                "--name-only",
                "--full-tree",
                "-z",
                &made.sha,
            ],
        };
        let left_behind = |why: String| {
            tracing::warn!("the index was not brought up to a commit: {why}");
        };
        let committed = match self.captured(root, &args, None, &[], LISTING_BYTES).await {
            Ok(committed) => names_of(&committed.bytes),
            Err(why) => return left_behind(why),
        };
        // A hook may have added files of its own to the commit. One the user
        // had staged already, and did not ask for, stays staged as it was.
        let follows = committed
            .iter()
            .filter(|file| apart.files.contains(file) || !apart.staged_before.contains(file));
        let list = path_list(follows.map(Vec::as_slice));
        if list.is_empty() {
            return;
        }
        let args = [
            "reset",
            "--quiet",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let literal = [("GIT_LITERAL_PATHSPECS", OsStr::new("1"))];
        // Another Git may hold the index for a moment.
        let mut wait = Duration::from_millis(25);
        loop {
            match self
                .captured(root, &args, Some(&list), &literal, LISTING_BYTES)
                .await
            {
                Ok(_) => return,
                Err(_) if wait < Duration::from_millis(500) => {
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                Err(why) => return left_behind(why),
            }
        }
    }

    pub(super) async fn push_route_of(
        &self,
        root: &Path,
        branch: &str,
    ) -> Result<PushRoute, GitActionError> {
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

    pub(super) async fn push_branch(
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commits_subject_is_its_first_paragraph() {
        assert_eq!(subject_of("\nFix it  \n\nBecause."), "Fix it");
        assert_eq!(subject_of("Fix\nit\n\nBecause."), "Fix it");
    }
}
