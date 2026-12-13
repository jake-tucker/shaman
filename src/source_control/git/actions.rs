//! A stacked git action as Git does it. A branch is made and files are staged
//! under the Repository's mutation guard, which the caller holds; a commit and
//! a push run the user's hooks, and perhaps a network, so each runs outside
//! it.
use super::{
    guarded::OnlyTo,
    hooked::{Stopped, Watched},
    index,
    programs::{settings_environment, trusting},
    pull_requests::{BASE_BRANCH, default_branch, no_option, short_name},
    *,
};
use crate::source_control::{
    ActionStanding, BranchActions, BranchChanges, ChangeBudget, CommitChanges, HookWatch,
    MadeCommit, MadePush, PullRequestTemplate, PushRoute, RemoteBranch, StagedCommit, naming,
    without_credentials,
};
use std::{collections::HashSet, ffi::OsStr};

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

/// How many commits, from the first made since, are read for whether one
/// undoes it.
const COMMITS_JUDGED: usize = 8;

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

/// What is said where a commit would hold less than whoever asked for it was
/// shown: `files`, which changed, are not in it.
fn would_leave_out(files: &[String]) -> String {
    const NAMED: usize = 5;
    let mut named = files
        .iter()
        .take(NAMED)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > NAMED {
        named.push_str(&format!(" and {} more", files.len() - NAMED));
    }
    format!(
        "Git would leave {named} out of the commit, though changed and shown to be in it, so \
         nothing is committed; look over what is there now, then ask again"
    )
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
    /// The files the index `environment` names stages, against `HEAD` where
    /// there is one by now, and whether those are all of them: there may be
    /// more than are read.
    async fn staged_files(
        &self,
        root: &Path,
        environment: &[(&str, &OsStr)],
        born: bool,
    ) -> Result<(Vec<Vec<u8>>, bool), String> {
        let args: &[&str] = if born {
            &["diff-index", "--cached", "--name-only", "-z", "HEAD", "--"]
        } else {
            &["ls-files", "--cached", "-z"]
        };
        self.captured(root, args, None, environment, self.listing_bytes)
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

    /// A copy of the Repository's index in `directory`, dated as it is (see
    /// [`index`]), so that staging there reads no file it need not, and every
    /// one it must.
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
        if let Some(own) = own {
            let copy = index.clone();
            tokio::task::spawn_blocking(move || index::copy(Path::new(&own), &copy))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("the index could not be read: {error}"))?;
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
        let read = [&index::WHOLE, read].concat();
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        self.captured(root, &read, None, &environment, LISTING_BYTES)
            .await
            .map(drop)
    }

    /// Has the index `environment` names, a copy, hold each of `names` as it
    /// stands in the Worktree at `root`, or nothing of one that does not.
    pub(super) async fn read_in(
        &self,
        root: &Path,
        environment: &[(&str, &OsStr)],
        names: impl IntoIterator<Item = &[u8]>,
    ) -> Result<(), String> {
        let args = [
            &index::WHOLE[..],
            &[
                "update-index",
                "--add",
                "--remove",
                "--replace",
                "-z",
                "--stdin",
            ],
        ]
        .concat();
        let list = path_list(names);
        self.captured(root, &args, Some(&list), environment, LISTING_BYTES)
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
                .captured(
                    root,
                    &[&index::WHOLE[..], &["add", "--all"]].concat(),
                    None,
                    &environment,
                    LISTING_BYTES,
                )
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
            &index::WHOLE[..],
            &[
                "add",
                "--all",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
        ]
        .concat();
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

    /// Which of `shown`, the files whoever asked was told are committed, are
    /// not among `files`, what is staged, though they changed. One that is as
    /// it was committed by now — put back since, or never but touched — is
    /// rightly left out. Each is read whole to tell, by an index that says
    /// nothing of when any was last read, and that calls each what Git does,
    /// whatever it was shown as: `dir/../a.txt` is `a.txt`.
    async fn left_out(
        &self,
        root: &Path,
        files: &[Vec<u8>],
        shown: &[String],
        born: bool,
    ) -> Result<Vec<String>, String> {
        let staged = files.iter().map(Vec::as_slice).collect::<HashSet<_>>();
        let missing = shown
            .iter()
            .map(|file| file.strip_prefix("./").unwrap_or(file))
            // One no text can name is not known by what it was shown as.
            .filter(|file| !file.contains(char::REPLACEMENT_CHARACTER) && !file.contains('\0'))
            .filter(|file| !staged.contains(file.as_bytes()))
            .collect::<std::collections::BTreeSet<_>>();
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        let at = root.to_owned();
        let missing = missing.into_iter().map(str::to_owned).collect::<Vec<_>>();
        // What stands at a path named may be a directory, whose files are told
        // of each by its own.
        let missing = tokio::task::spawn_blocking(move || {
            missing
                .into_iter()
                .filter(|file| {
                    !std::fs::symlink_metadata(at.join(file)).is_ok_and(|there| there.is_dir())
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| error.to_string())?;
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        let directory = tempfile::Builder::new()
            .prefix("shaman-index-")
            .tempdir()
            .map_err(|error| error.to_string())?;
        let index = directory.path().join("index");
        self.empty_index(root, &index, born).await?;
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        self.read_in(root, &environment, missing.iter().map(String::as_bytes))
            .await
            .map_err(|why| {
                format!(
                    "whether the commit would hold every file shown to be in it could not be \
                     told, so nothing is committed: {why}"
                )
            })?;
        let (mut changed, _) = self.staged_files(root, &environment, born).await?;
        changed.retain(|file| !staged.contains(file.as_slice()));
        // Where the disk takes one case for the other, so does Git as it
        // stages, but not as it is told of a file by name.
        if !changed.is_empty() && self.ignores_case(root).await? {
            let staged = files
                .iter()
                .map(|file| file.to_ascii_lowercase())
                .collect::<HashSet<_>>();
            changed.retain(|file| !staged.contains(&file.to_ascii_lowercase()));
        }
        Ok(changed
            .iter()
            .map(|file| String::from_utf8_lossy(file).into_owned())
            .collect())
    }

    /// Whether Git takes two names that differ in case alone for one file, as
    /// it found the disk to when it made the Repository.
    async fn ignores_case(&self, root: &Path) -> Result<bool, String> {
        let args = ["config", "--type=bool", "--get", "core.ignoreCase"];
        Ok(self.text(root, &args).await?.as_deref() == Some("true"))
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
        // Its hooks are the user's to have run, who asked for it.
        let watched = trusting(self.run_watched(
            root,
            &[&index::WHOLE[..], &["commit", "--quiet", "--file=-"]].concat(),
            Some(message.as_bytes()),
            &environment,
            watch,
        ))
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
                .staged_files(root, &environment, true)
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
    /// on it since, a commit its own hook made among them. Only where a later
    /// one undoes that one, or that one shows nothing of `staged` and a later
    /// one does, was it somebody else's, made in the moment before Git looked.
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
        let landed = succeeded
            || commits.iter().enumerate().any(|(at, commit)| {
                of(&staged.tree, commit) || of(&holds, commit) || Some(at) == on_it && says(commit)
            });
        if !landed {
            return None;
        }
        let is = |known: &dyn Fn(&ReadCommit) -> bool| on_it.is_some_and(|at| known(&commits[at]));
        let mut ours = None;
        if !is(&|commit| of(&staged.tree, commit) || of(&holds, commit)) {
            if let Some(at) = on_it {
                ours = self.undoing(root, staged, &commits, at).await;
            }
            if ours.is_none() && !is(&says) {
                ours = commits.iter().rposition(|commit| {
                    commit.parent != staged.parent
                        && (of(&staged.tree, commit)
                            || says(commit) && (succeeded || of(&holds, commit)))
                });
            }
        }
        Some(commits.swap_remove(ours.or(on_it)?))
    }

    /// Which of `commits`, the newest first, was made of `staged` on top of
    /// the one `at`, undoing it: none where that one was made of `staged`
    /// itself, whatever a hook committed on it then.
    ///
    /// One made of an index that had not heard of the other has files that
    /// one changed as they were staged here, while a commit made of the index
    /// the other left behind keeps them as it has them.
    async fn undoing(
        &self,
        root: &Path,
        staged: &StagedCommit,
        commits: &[ReadCommit],
        at: usize,
    ) -> Option<usize> {
        let before = staged.parent.as_deref();
        let as_staged = staged.tree.as_deref()?;
        let on_it = &commits[at].sha;
        let mut later = (0..at).rev().take(COMMITS_JUDGED).peekable();
        later.peek()?;
        let mut theirs = Vec::new();
        self.changed_between(root, before, on_it, &mut theirs)
            .await
            .ok()?;
        let mut unlike = Vec::new();
        self.changed_between(root, Some(as_staged), on_it, &mut unlike)
            .await
            .ok()?;
        theirs.retain(|file| unlike.contains(file));
        for at in later {
            let commit = &commits[at];
            let mut unlike = Vec::new();
            let whole = self
                .changed_between(root, Some(as_staged), &commit.sha, &mut unlike)
                .await
                .ok()?;
            if !whole || theirs.iter().all(|file| unlike.contains(file)) {
                continue;
            }
            // Somebody may have taken back a commit of their own, with nothing
            // of what is staged here in it.
            let mut changes = Vec::new();
            self.changed_between(root, commit.parent.as_deref(), &commit.sha, &mut changes)
                .await
                .ok()?;
            let of_ours = |files: &Vec<Vec<u8>>| files.iter().any(|file| changes.contains(file));
            if staged.files.as_ref().is_none_or(of_ours) {
                return Some(at);
            }
        }
        None
    }

    /// The tree a commit of what `index` stages would have.
    async fn tree_of(&self, root: &Path, staged: &Path) -> Option<String> {
        let environment = [("GIT_INDEX_FILE", staged.as_os_str())];
        self.captured(
            root,
            &[&index::WHOLE[..], &["write-tree"]].concat(),
            None,
            &environment,
            128,
        )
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

/// One push of a branch, as Git is asked for it.
pub(super) struct Pushed<'a> {
    /// The Repository Git pushes from.
    pub(super) directory: &'a Path,
    /// The Worktree whose branch it is.
    pub(super) settled_in: &'a Path,
    pub(super) remote: &'a str,
    /// What is pushed, as `directory`'s Repository names it.
    pub(super) from: &'a str,
    pub(super) sha: &'a str,
    pub(super) set_upstream: bool,
    pub(super) environment: &'a [(&'a str, &'a OsStr)],
}

impl GitSourceControl {
    /// The commit `branch` stands at, to be pushed.
    pub(super) async fn commit_to_push(
        &self,
        root: &Path,
        branch: &str,
    ) -> Result<String, GitActionError> {
        self.commit_of(root, &format!("refs/heads/{branch}"))
            .await
            .map_err(failed)?
            .ok_or_else(|| {
                refused(
                    GitActionErrorKind::InvalidRequest,
                    "the branch has no commit to push",
                )
            })
    }

    /// Has Git make `push` along `route`, and reads what came of it.
    pub(super) async fn pushed(
        &self,
        push: Pushed<'_>,
        route: &PushRoute,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError> {
        let (root, sha) = (push.settled_in, push.sha.to_owned());
        let target = format!("refs/heads/{}", route.branch);
        let refspec = format!("{}:{target}", push.from);
        let mut args = cloning::NO_COMMAND_TRANSPORT.to_vec();
        args.extend(["push", "--porcelain"]);
        args.extend(push.set_upstream.then_some("--set-upstream"));
        args.extend(["--", push.remote, &refspec]);
        let environment = push
            .environment
            .iter()
            .copied()
            .chain(SPEAKS_PLAINLY.map(|(name, value)| (name, OsStr::new(value))))
            .collect::<Vec<_>>();
        let watched = self
            .run_watched(push.directory, &args, None, &environment, watch)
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

impl GitSourceControl {
    /// Whether `remote`, as Git run in `directory` with `environment` takes it,
    /// has the branch `branch`; nothing where it did not answer.
    pub(super) async fn asked_for_branch(
        &self,
        directory: &Path,
        remote: &str,
        branch: &str,
        environment: &[(impl AsRef<str>, String)],
    ) -> Option<RemoteBranch> {
        let reference = format!("refs/heads/{branch}");
        let mut args = cloning::NO_COMMAND_TRANSPORT.to_vec();
        args.extend(["ls-remote", "--exit-code", "--", remote, &reference]);
        let environment = environment
            .iter()
            .map(|(name, value)| (name.as_ref(), value.as_str()))
            .collect::<Vec<_>>();
        let asked = self
            .run(directory, &args, self.remote_timeout, None, &environment)
            .await;
        // Git answers 2 where the remote has no such ref, and anything else
        // where it could not be asked.
        match asked.ok()?.status.code()? {
            0 => Some(RemoteBranch::There),
            2 => Some(RemoteBranch::Missing),
            _ => None,
        }
    }

    /// What `remote` `answered` of `branch`, or where it did not, whether it
    /// had one when last heard of.
    async fn branch_heard_of(
        &self,
        root: &Path,
        remote: &str,
        branch: &str,
        answered: Option<RemoteBranch>,
    ) -> Result<RemoteBranch, GitActionError> {
        if let Some(answered) = answered {
            return Ok(answered);
        }
        let known = self
            .commit_of(root, &format!("refs/remotes/{remote}/{branch}"))
            .await
            .map_err(failed)?;
        Ok(if known.is_some() {
            RemoteBranch::There
        } else {
            RemoteBranch::Unheard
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
        // As the commit itself will read them.
        trusting(self.changes_read_apart(root, paths, budget)).await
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
        shown: &[String],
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
        // Filters and all: what they make of a file is what is committed.
        trusting(self.stage(root, &index, paths)).await?;
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        let (files, all_listed) = self
            .staged_files(root, &environment, born)
            .await
            .map_err(failed)?;
        let (staged_before, all_before) =
            self.staged_files(root, &[], born).await.map_err(failed)?;
        // Whatever keeps Git from seeing a change, nobody is to find out from
        // the commit that what they were shown is not in it.
        if all_listed {
            let left_out = trusting(self.left_out(root, &files, shown, born))
                .await
                .map_err(failed)?;
            if !left_out.is_empty() {
                return Err(failed(would_leave_out(&left_out)));
            }
        }
        // A merge that changes nothing is concluded all the same.
        if files.is_empty() && all_listed && !standing.concluding {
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
            only_to: None,
        })
    }

    async fn push(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError> {
        let sha = self.commit_to_push(root, branch).await?;
        let mut settings = Vec::new();
        if let Some(url) = &route.only_to {
            let only = OnlyTo::new(url);
            settings = only.settings;
            settings.push((format!("remote.{}.pushurl", route.remote), only.name));
        }
        let ssh = trusting(self.unasking_ssh(root)).await;
        let mut environment = cloning::unasking_environment(ssh.as_deref())
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect::<Vec<_>>();
        if !settings.is_empty() {
            environment.extend(settings_environment(&settings));
        }
        let environment = environment
            .iter()
            .map(|(name, value)| (name.as_str(), OsStr::new(value)))
            .collect::<Vec<_>>();
        trusting(self.pushed(
            Pushed {
                directory: root,
                settled_in: root,
                remote: &route.remote,
                from: &format!("refs/heads/{branch}"),
                sha: &sha,
                set_upstream: route.set_upstream,
                environment: &environment,
            },
            route,
            watch,
        ))
        .await
    }
    async fn remote_branch(
        &self,
        root: &Path,
        remote: &str,
        branch: &str,
    ) -> Result<RemoteBranch, GitActionError> {
        self.check_branch_name(root, branch).await?;
        let answered = if no_option(remote) {
            let environment = self.unasking(root).await;
            self.asked_for_branch(root, remote, branch, &environment)
                .await
        } else {
            None
        };
        self.branch_heard_of(root, remote, branch, answered).await
    }

    async fn remote_branch_guarded(
        &self,
        root: &Path,
        remote: &str,
        branch: &str,
        url: &str,
        apart: &Path,
    ) -> Result<RemoteBranch, GitActionError> {
        self.check_branch_name(root, branch).await?;
        let answered = self.branch_at(url, branch, apart).await?;
        self.branch_heard_of(root, remote, branch, answered).await
    }

    async fn settings_left_out(&self, root: &Path) -> Vec<String> {
        self.of_remotes_left_out(root).await
    }

    async fn push_guarded(
        &self,
        root: &Path,
        branch: &str,
        route: &PushRoute,
        url: &str,
        apart: &Path,
        watch: &HookWatch<'_>,
    ) -> Result<MadePush, GitActionError> {
        self.pushed_guarded(root, branch, route, url, apart, watch)
            .await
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

    /// A Repository of one commit, with hooks of its own.
    struct Repository {
        _directory: tempfile::TempDir,
        hooks: PathBuf,
        main: PathBuf,
        git: GitSourceControl,
    }

    impl Repository {
        async fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = crate::paths::canonical(directory.path()).unwrap();
            let configuration = root.join("configuration");
            let (hooks, main) = (root.join("hooks"), root.join("main"));
            std::fs::create_dir(&hooks).unwrap();
            std::fs::create_dir(&main).unwrap();
            std::fs::write(
                &configuration,
                format!(
                    "[user]\nname = T\nemail = t@example.invalid\n[core]\nautocrlf = false\n\
                     hooksPath = \"{}\"\n[commit]\ngpgsign = false\n\
                     [init]\ndefaultBranch = main\n",
                    hooks.display().to_string().replace('\\', "/")
                ),
            )
            .unwrap();
            let repository = Self {
                _directory: directory,
                hooks,
                main,
                git: GitSourceControl::default().with_configuration_file(configuration),
            };
            let main = &repository.main;
            repository
                .git
                .mutate(main, &["init", "--quiet"])
                .await
                .unwrap();
            repository.write("a.txt", "a\n");
            repository.write("both.txt", "both\n");
            repository.commit_all("begin").await;
            repository
        }

        fn write(&self, file: &str, text: &str) {
            std::fs::write(self.main.join(file), text).unwrap();
        }

        fn hook(&self, hook: &str, body: &str) {
            let path = self.hooks.join(hook);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        /// Hooks that change both what a commit holds and what it says, and
        /// so leave it neither the tree nor the subject it was asked with.
        fn rewrites(&self) {
            self.hook(
                "pre-commit",
                "[ -e .git/noted ] && exit 0\necho tidy >> a.txt\necho made > made.txt\n\
                 git add a.txt made.txt",
            );
            self.hook(
                "commit-msg",
                "[ -e .git/noted ] && exit 0\necho 'ABC-1 rewritten' > \"$1\"",
            );
        }

        async fn commit_all(&self, subject: &str) -> String {
            let args = ["add", "--all"];
            self.git.mutate(&self.main, &args).await.unwrap();
            let args = ["commit", "--quiet", "-m", subject];
            self.git.mutate(&self.main, &args).await.unwrap();
            self.head().await
        }

        async fn head(&self) -> String {
            let head = self.git.commit_of(&self.main, "HEAD").await.unwrap();
            head.unwrap()
        }

        async fn log(&self) -> String {
            let args = ["log", "--format=%s"];
            self.git.text(&self.main, &args).await.unwrap().unwrap()
        }

        async fn stage(&self, files: &[&str]) -> StagedCommit {
            let standing = self.git.action_standing(&self.main).await.unwrap();
            let files = files
                .iter()
                .map(|file| (*file).to_owned())
                .collect::<Vec<_>>();
            self.git
                .stage_for_commit(&self.main, &standing, Some(&files), &files)
                .await
                .unwrap()
        }

        /// Stages everything changed, or `files` alone, whoever asked having
        /// been shown `shown`.
        async fn stage_shown(
            &self,
            files: Option<&[&str]>,
            shown: &[&str],
        ) -> Result<StagedCommit, GitActionError> {
            let owned = |files: &[&str]| files.iter().map(|file| (*file).to_owned()).collect();
            let files: Option<Vec<String>> = files.map(owned);
            let shown: Vec<String> = owned(shown);
            let standing = self.git.action_standing(&self.main).await.unwrap();
            self.git
                .stage_for_commit(&self.main, &standing, files.as_deref(), &shown)
                .await
        }

        /// What `revision` holds: every file, with what is in it.
        async fn tree(&self, revision: &str) -> Vec<(String, String)> {
            let args = ["ls-tree", "-r", "--name-only", revision];
            let names = self.git.text(&self.main, &args).await.unwrap().unwrap();
            let mut tree = Vec::new();
            for name in names.lines() {
                let blob = format!("{revision}:{name}");
                let args = ["cat-file", "blob", &blob];
                let held = self.git.text(&self.main, &args).await.unwrap().unwrap();
                tree.push((name.to_owned(), held));
            }
            tree
        }

        /// Has Git tell a file changed by when it changed and its size alone,
        /// which every system lets a test set.
        async fn tells_by_time(&self) {
            for (key, value) in [("core.trustctime", "false"), ("core.checkStat", "minimal")] {
                let args = ["config", "--local", key, value];
                self.git.mutate(&self.main, &args).await.unwrap();
            }
        }

        fn date(&self, file: &str) {
            let second = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
            std::fs::File::options()
                .write(true)
                .open(self.main.join(file))
                .unwrap()
                .set_modified(second)
                .unwrap();
        }

        /// Writes each of `files`, each as long as what it is written over,
        /// within the one second it was last recorded in and the index was
        /// written in: nothing but the index's own date gives it away.
        async fn write_unnoticed(&self, files: &[(&str, &str)]) {
            for (file, _) in files {
                self.date(file);
            }
            let refresh = ["update-index", "-q", "--refresh"];
            let _ = self.git.mutate(&self.main, &refresh).await;
            for (file, text) in files {
                let before = std::fs::metadata(self.main.join(file)).unwrap().len();
                assert_eq!(before, text.len() as u64, "{file} is as long as before");
                self.write(file, text);
                self.date(file);
            }
            self.date(".git/index");
        }

        /// Commits `staged` as Git does once it was last looked at where the
        /// branch stands.
        async fn commit(&self, staged: &StagedCommit) -> Result<MadeCommit, GitActionError> {
            let (_canceller, cancellation) = crate::source_control::Canceller::new();
            let watch = HookWatch {
                timeout: Duration::from_secs(30),
                grace: Duration::ZERO,
                cancellation,
                tell: &|_| {},
            };
            self.git
                .commit_as_it_stands(&self.main, staged, "ours", &watch)
                .await
        }
    }

    fn held(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|(name, text)| ((*name).to_owned(), text.trim_end().to_owned()))
            .collect()
    }

    /// A file written over within the second its index was, to the same size,
    /// is committed as any other is: named or not, on its own, or as a merge is
    /// concluded; however the index is kept.
    #[tokio::test]
    async fn a_change_only_the_indexs_own_date_gives_away_is_committed() {
        let cases = [false, true].into_iter().flat_map(|split| {
            [(true, false), (false, false), (false, true)]
                .into_iter()
                .map(move |(named, merging)| (split, named, merging))
        });
        futures_util::future::join_all(cases.map(|(split, named, merging)| async move {
            let written = [("a.txt", "A\n"), ("both.txt", "BOTH\n")];
            let case = format!("named {named}, merging {merging}, split {split}");
            let repository = Repository::new().await;
            repository.tells_by_time().await;
            let git = async |args: &[&str]| {
                repository.git.mutate(&repository.main, args).await.unwrap();
            };
            if split {
                git(&["config", "--local", "core.splitIndex", "true"]).await;
                git(&["update-index", "--split-index"]).await;
            }
            let mut expected = held(&written);
            if merging {
                git(&["switch", "--quiet", "-c", "other"]).await;
                repository.write("other.txt", "other\n");
                repository.commit_all("other").await;
                git(&["switch", "--quiet", "main"]).await;
                git(&["merge", "--quiet", "--no-commit", "--no-ff", "other"]).await;
                expected.push(("other.txt".to_owned(), "other".to_owned()));
            }
            repository.write_unnoticed(&written).await;
            let shared = || {
                let files = std::fs::read_dir(repository.main.join(".git")).unwrap();
                files
                    .filter(|file| {
                        let name = file.as_ref().unwrap().file_name();
                        name.to_string_lossy().starts_with("sharedindex.")
                    })
                    .count()
            };
            let before = shared();

            // Shown nothing, so that what is staged is all Git's doing.
            let files = ["a.txt", "both.txt"];
            let staged = repository
                .stage_shown(named.then_some(&files[..]), &[])
                .await
                .unwrap();
            assert_eq!(shared(), before, "nothing is written beside it, {case}");
            let made = repository.commit(&staged).await.unwrap();
            assert_eq!(shared(), before, "nor as it is committed, {case}");

            assert_eq!(repository.tree(&made.sha).await, expected, "{case}");
        }))
        .await;
    }

    /// What is written of a change, and what a plan says is to be committed,
    /// miss none of it either.
    #[tokio::test]
    async fn a_change_only_the_indexs_own_date_gives_away_is_read_and_listed() {
        futures_util::future::join_all(
            [None, Some(vec!["a.txt".to_owned(), "both.txt".to_owned()])]
                .into_iter()
                .map(|named| async move {
                    let repository = Repository::new().await;
                    repository.tells_by_time().await;
                    repository
                        .write_unnoticed(&[("a.txt", "A\n"), ("both.txt", "BOTH\n")])
                        .await;
                    let (git, main) = (&repository.git, &repository.main);
                    let listed = git.local_status(main).await.unwrap();
                    let names = |files: &[WorkingTreeFile]| {
                        files
                            .iter()
                            .map(|file| file.path.clone())
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(names(&listed.unstaged), ["a.txt", "both.txt"]);
                    let budget = ChangeBudget {
                        summary: 10_000,
                        patch: 10_000,
                        log: 10_000,
                    };
                    let read = git
                        .changes_to_commit(main, named.as_deref(), budget)
                        .await
                        .unwrap();
                    assert_eq!(names(&read.files), ["a.txt", "both.txt"]);
                    assert!(
                        read.patch.contains("+A\n") && read.patch.contains("+BOTH\n"),
                        "{}",
                        read.patch
                    );
                }),
        )
        .await;
    }

    /// Whatever it is that keeps Git from seeing a change — here, having been
    /// told not to look — a commit holds no less than was shown to be in it.
    #[tokio::test]
    async fn a_commit_that_would_leave_out_what_was_shown_to_be_in_it_is_not_made() {
        futures_util::future::join_all([false, true].into_iter().map(|named| async move {
            let repository = Repository::new().await;
            let blind = ["update-index", "--assume-unchanged", "both.txt"];
            repository
                .git
                .mutate(&repository.main, &blind)
                .await
                .unwrap();
            repository.write("a.txt", "ours\n");
            repository.write("both.txt", "ours, and changed\n");
            let files = ["a.txt", "both.txt"];
            let files = named.then_some(&files[..]);
            let shown = ["a.txt", "./both.txt"];

            let refused = repository.stage_shown(files, &shown).await.unwrap_err();
            assert_eq!(refused.kind, GitActionErrorKind::GitFailed);
            assert!(
                refused.message.contains("leave both.txt out")
                    && !refused.message.contains("a.txt"),
                "{}",
                refused.message
            );
            // Nor where it would hold nothing at all.
            repository.write("a.txt", "a\n");
            let refused = repository.stage_shown(files, &shown).await.unwrap_err();
            assert_eq!(refused.kind, GitActionErrorKind::GitFailed);

            // One put back since, or gone, or no file, has every reason to be
            // left out.
            repository.write("a.txt", "ours\n");
            repository.write("both.txt", "both\n");
            let shown = ["a.txt", "both.txt", "never.txt", ".git", "\u{fffd}.txt"];
            let staged = repository.stage_shown(files, &shown).await.unwrap();
            assert_eq!(staged.files, Some(vec![b"a.txt".to_vec()]));
            let made = repository.commit(&staged).await.unwrap();
            assert_eq!(
                repository.tree(&made.sha).await,
                held(&[("a.txt", "ours"), ("both.txt", "both")])
            );
        }))
        .await;
    }

    /// A file is the one it is whatever it was shown as, and is found staged
    /// under the name Git has for it; or told to be missing by that name.
    #[tokio::test]
    async fn a_file_shown_by_another_name_is_known_for_the_one_it_is() {
        let repository = Repository::new().await;
        std::fs::create_dir(repository.main.join("dir")).unwrap();
        repository.write("dir/x.txt", "x\n");
        let before = repository.commit_all("before").await;
        repository.write("a.txt", "ours\n");
        repository.write("dir/x.txt", "ours\n");
        let whole = |file: &str| repository.main.join(file).to_str().unwrap().to_owned();
        let mut spelled = vec![
            ["dir/../a.txt".to_owned(), "dir//x.txt".to_owned()],
            ["./a.txt".to_owned(), "./dir/./x.txt".to_owned()],
            [whole("a.txt"), whole("dir/x.txt")],
        ];
        if cfg!(windows) {
            spelled.push([".\\a.txt".to_owned(), "dir\\x.txt".to_owned()]);
        }
        let both = Some(vec![b"a.txt".to_vec(), b"dir/x.txt".to_vec()]);
        let ignores_case = async |whether| {
            let args = ["config", "--local", "core.ignoreCase", whether];
            repository
                .git
                .mutate(&repository.main, &args)
                .await
                .unwrap();
        };
        // These are its names whatever is made of their case.
        ignores_case("false").await;
        for shown in &spelled {
            let shown = shown.each_ref().map(String::as_str);
            for files in [None, Some(&shown[..])] {
                let staged = repository.stage_shown(files, &shown).await.unwrap();
                assert_eq!(staged.files, both, "{shown:?}, named {}", files.is_some());
            }
        }
        // One file where the disk has it so, and none at all where it does not.
        ignores_case("true").await;
        let cased = ["A.TXT", "DIR/x.txt"];
        let staged = repository.stage_shown(None, &cased).await.unwrap();
        assert_eq!(staged.files, both);

        // Nothing outside the Worktree is ever in a commit of it.
        let refused = repository
            .stage_shown(None, &["a.txt", "../x"])
            .await
            .unwrap_err();
        assert!(
            refused.message.contains("every file shown") && refused.message.contains("'../x'"),
            "{}",
            refused.message
        );

        let blind = ["update-index", "--assume-unchanged", "dir/x.txt"];
        repository
            .git
            .mutate(&repository.main, &blind)
            .await
            .unwrap();
        for shown in &spelled {
            let shown = shown.each_ref().map(String::as_str);
            let refused = repository.stage_shown(None, &shown).await.unwrap_err();
            assert!(
                refused.message.contains("leave dir/x.txt out"),
                "{shown:?}: {}",
                refused.message
            );
        }
        assert_eq!(repository.head().await, before);
    }

    /// Asking a remote waits on reaching it, for longer than anything read
    /// here is given, and not for ever.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_remote_slow_to_be_reached_is_waited_on_for_longer_than_a_read() {
        use std::os::unix::fs::PermissionsExt as _;

        let repository = Repository::new().await;
        let root = repository.hooks.parent().unwrap().to_owned();
        // What stands in for SSH runs what it is asked to here, once it has
        // been half a second about it.
        let ssh = root.join("slow-ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\nfor asked; do :; done\nsleep 0.5\nexec sh -c \"$asked\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let url = format!("git@example.invalid:{}", repository.main.display());
        // The ssh is the user's own to name: one their Repository names is not
        // run for whoever is not trusted with it.
        for args in [
            [
                "config",
                "--global",
                "core.sshCommand",
                &ssh.display().to_string(),
            ],
            ["config", "--global", "ssh.variant", "ssh"],
            ["config", "--local", "remote.origin.url", &url],
        ] {
            repository
                .git
                .mutate(&repository.main, &args)
                .await
                .unwrap();
        }
        let asked = async |git: &GitSourceControl, branch| {
            git.remote_branch(&repository.main, "origin", branch)
                .await
                .unwrap()
        };
        assert_eq!(asked(&repository.git, "main").await, RemoteBranch::There);
        assert_eq!(
            asked(&repository.git, "releese").await,
            RemoteBranch::Missing
        );
        let hasty = GitSourceControl::default()
            .with_configuration_file(root.join("configuration"))
            .with_remote_timeout(Duration::from_millis(50));
        assert_eq!(asked(&hasty, "main").await, RemoteBranch::Unheard);
    }

    /// A commit Git made on a branch that had just moved holds none of what
    /// moved it, and is taken back rather than left to undo it: whatever its
    /// hooks made of it, and whatever the one that moved it says or shares
    /// with it. Git reads where the branch stands a moment after it is last
    /// looked at here, which running the commit alone stands in for.
    #[tokio::test]
    async fn a_commit_made_on_a_branch_that_had_just_moved_is_taken_back() {
        let mut cases = Vec::new();
        for rewritten in [false, true] {
            for (says, theirs) in [
                ("theirs", &[("b.txt", "theirs\n")][..]),
                // As ours does.
                ("ours", &[("b.txt", "theirs\n")]),
                // A file of ours, otherwise.
                ("theirs", &[("both.txt", "theirs\n")]),
                // Some of ours as it is, or as its hooks make it, and more.
                (
                    "ours",
                    &[
                        ("a.txt", "ours\n"),
                        ("made.txt", "made\n"),
                        ("b.txt", "b\n"),
                    ],
                ),
            ] {
                cases.push(async move {
                    let repository = Repository::new().await;
                    repository.write("a.txt", "ours\n");
                    repository.write("both.txt", "ours\n");
                    let staged = repository.stage(&["a.txt", "both.txt"]).await;
                    assert_eq!(
                        staged.files,
                        Some(vec![b"a.txt".to_vec(), b"both.txt".to_vec()])
                    );
                    let tree = staged.tree.clone().unwrap();
                    assert_eq!(
                        repository.tree(&tree).await,
                        held(&[("a.txt", "ours"), ("both.txt", "ours")])
                    );
                    repository.write("a.txt", "a\n");
                    repository.write("both.txt", "both\n");
                    for (file, text) in theirs {
                        repository.write(file, text);
                    }
                    let moved = repository.commit_all(says).await;
                    if rewritten {
                        repository.rewrites();
                    }

                    let refused = repository.commit(&staged).await;

                    let case = format!("{says} {theirs:?}, rewritten: {rewritten}");
                    assert_eq!(
                        refused.expect_err(&case).kind,
                        GitActionErrorKind::WorktreeMoved,
                        "{case}"
                    );
                    assert_eq!(repository.head().await, moved, "{case}");
                    let mut holds = std::collections::BTreeMap::from([
                        ("a.txt", "a\n"),
                        ("both.txt", "both\n"),
                    ]);
                    holds.extend(theirs.iter().copied());
                    let holds = holds.into_iter().collect::<Vec<_>>();
                    assert_eq!(repository.tree("HEAD").await, held(&holds), "{case}");
                });
            }
        }
        futures_util::future::join_all(cases).await;
    }

    /// Seen to have moved, the branch is not committed to at all.
    #[tokio::test]
    async fn no_commit_is_made_on_a_branch_seen_to_have_moved() {
        let repository = Repository::new().await;
        repository.write("a.txt", "ours\n");
        let staged = repository.stage(&["a.txt"]).await;
        repository.write("b.txt", "theirs\n");
        let moved = repository.commit_all("theirs").await;
        let (_canceller, cancellation) = crate::source_control::Canceller::new();
        let watch = HookWatch {
            timeout: Duration::from_secs(30),
            grace: Duration::ZERO,
            cancellation,
            tell: &|_| {},
        };

        let refused = repository
            .git
            .commit(&repository.main, &staged, "ours", &watch)
            .await;

        assert_eq!(refused.unwrap_err().kind, GitActionErrorKind::WorktreeMoved);
        assert_eq!(repository.head().await, moved);
    }

    /// What a hook commits once a commit is made is made of what that one
    /// left, and keeps it, however the same hooks rewrote it: both stand, and
    /// the first is the one made.
    #[tokio::test]
    async fn a_commit_a_hook_makes_after_is_never_taken_for_ours() {
        let mut cases = Vec::new();
        for rewritten in [false, true] {
            for then in [
                "echo note > note.txt; git add note.txt",
                "echo note >> a.txt; git add a.txt",
                // What the hook before it made, put away again.
                "git rm --quiet --force --ignore-unmatch made.txt",
            ] {
                cases.push(async move {
                    let repository = Repository::new().await;
                    if rewritten {
                        repository.rewrites();
                    }
                    repository.hook(
                        "post-commit",
                        &format!(
                            "[ -e .git/noted ] && exit 0\ntouch .git/noted\n{then}\n\
                             git commit --quiet --allow-empty -m note"
                        ),
                    );
                    repository.write("a.txt", "ours\n");
                    repository.write("both.txt", "ours\n");
                    let staged = repository.stage(&["a.txt", "both.txt"]).await;

                    let made = repository.commit(&staged).await;

                    let case = format!("{then}, rewritten: {rewritten}");
                    let made = made.expect(&case);
                    let ours = if rewritten { "ABC-1 rewritten" } else { "ours" };
                    assert_eq!(made.subject, ours, "{case}");
                    assert_eq!(repository.log().await, format!("note\n{ours}\nbegin"));
                    let before = repository
                        .git
                        .commit_of(&repository.main, "HEAD~1")
                        .await
                        .unwrap();
                    assert_eq!(before.as_ref(), Some(&made.sha), "{case}");
                    let mut holds = held(&[("a.txt", "ours"), ("both.txt", "ours")]);
                    if rewritten {
                        holds[0].1 = "ours\ntidy".to_owned();
                        holds.push(("made.txt".to_owned(), "made".to_owned()));
                    }
                    assert_eq!(repository.tree(&made.sha).await, holds, "{case}");
                });
            }
        }
        futures_util::future::join_all(cases).await;
    }
}
