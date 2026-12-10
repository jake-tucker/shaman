//! A Worktree's status, its Repository's remotes, and a pull request's head
//! fetched from its base remote and checked out — locally, or in a Managed
//! Worktree of its own — as Git reads and does them. Every ref and Worktree
//! this moves is moved under its Repository's mutation guard, which its
//! caller holds.
use super::*;
use crate::source_control::{
    CheckedOutPullRequest, CommitSummary, GitRemote, LocalWorkingTreeStatus, PullRequestCheckedOut,
    PullRequestCheckoutPlace, PullRequestCheckoutPlan, PullRequestCheckoutRefusal, PullRequestPush,
    naming, pull_request_branch,
};

/// The ref a pull request's head is fetched into, private to Shaman.
fn fetched_ref(number: u64) -> String {
    format!("refs/shaman/pull/{number}")
}

/// What Git said refusing a switch or merge, read for untracked files it
/// would overwrite.
fn checkout_refusal(stderr: &str) -> PullRequestCheckoutRefusal {
    if stderr.contains("untracked working tree files would be") {
        PullRequestCheckoutRefusal::UntrackedCollision(stderr.trim().to_owned())
    } else if stderr.contains("would be overwritten") || stderr.contains("local changes") {
        PullRequestCheckoutRefusal::TrackedChanges
    } else {
        PullRequestCheckoutRefusal::Failed(stderr.trim().to_owned())
    }
}

/// `git status --porcelain=v2 --branch -z` read: the branch headers and
/// every entry.
fn parse_status(bytes: &[u8], status: &mut LocalWorkingTreeStatus) {
    let fields = bytes
        .split(|byte| *byte == 0)
        .map(|field| String::from_utf8_lossy(field).into_owned())
        .collect::<Vec<_>>();
    let mut at = 0;
    let change = |letter: char| WorkingTreeFile {
        path: String::new(),
        change: letter.to_string(),
    };
    while at < fields.len() {
        let field = &fields[at];
        at += 1;
        if let Some(header) = field.strip_prefix("# ") {
            if let Some(oid) = header.strip_prefix("branch.oid ") {
                status.head_sha = (oid != "(initial)").then(|| oid.to_owned());
            } else if let Some(head) = header.strip_prefix("branch.head ") {
                status.branch = (head != "(detached)").then(|| head.to_owned());
            } else if let Some(upstream) = header.strip_prefix("branch.upstream ") {
                status.upstream_ref = Some(upstream.to_owned());
            } else if let Some(counts) = header.strip_prefix("branch.ab ") {
                for count in counts.split(' ') {
                    if let Some(ahead) = count.strip_prefix('+') {
                        status.ahead_count = ahead.parse().unwrap_or_default();
                    } else if let Some(behind) = count.strip_prefix('-') {
                        status.behind_count = behind.parse().unwrap_or_default();
                    }
                }
            }
            continue;
        }
        let (kind, path_at) = match field.as_bytes().first() {
            Some(b'1') => ("ordinary", 8),
            Some(b'2') => ("renamed", 9),
            Some(b'u') => ("unmerged", 10),
            Some(b'?') => {
                status.untracked.push(field[2..].to_owned());
                continue;
            }
            _ => continue,
        };
        let parts = field.splitn(path_at + 1, ' ').collect::<Vec<_>>();
        let (Some(codes), Some(path)) = (parts.get(1), parts.get(path_at)) else {
            continue;
        };
        if kind == "renamed" {
            // The path it was renamed from follows as a field of its own.
            at += 1;
        }
        let mut codes = codes.chars();
        let (staged, unstaged) = (codes.next(), codes.next());
        if kind == "unmerged" {
            status.unstaged.push(WorkingTreeFile {
                path: (*path).to_owned(),
                change: "U".to_owned(),
            });
            continue;
        }
        if let Some(letter) = staged.filter(|letter| *letter != '.') {
            status.staged.push(WorkingTreeFile {
                path: (*path).to_owned(),
                ..change(letter)
            });
        }
        if let Some(letter) = unstaged.filter(|letter| *letter != '.') {
            status.unstaged.push(WorkingTreeFile {
                path: (*path).to_owned(),
                ..change(letter)
            });
        }
    }
}

/// The Repository's default branch, from its remote-tracking and local refs
/// as `for-each-ref` lists them, each a name and the ref it points to:
/// `upstream`'s — the branch its `HEAD` names, else its `main` or `master` —
/// else `origin`'s alike, else a local `main` or `master`.
fn default_branch(listed: &str) -> Option<String> {
    let refs = listed
        .lines()
        .filter_map(|line| {
            let (name, symref) = line.split_once('\u{1f}')?;
            Some((name.to_owned(), symref.to_owned()))
        })
        .collect::<Vec<_>>();
    let has = |name: &str| refs.iter().any(|(listed, _)| listed == name);
    for remote in ["upstream", "origin"] {
        let head = format!("refs/remotes/{remote}/HEAD");
        if let Some((_, symref)) = refs.iter().find(|(name, _)| *name == head)
            && let Some(short) = symref.strip_prefix("refs/remotes/")
        {
            return Some(short.to_owned());
        }
        for branch in ["main", "master"] {
            if has(&format!("refs/remotes/{remote}/{branch}")) {
                return Some(format!("{remote}/{branch}"));
            }
        }
    }
    ["main", "master"]
        .into_iter()
        .find(|branch| has(&format!("refs/heads/{branch}")))
        .map(str::to_owned)
}

impl GitSourceControl {
    /// What `args` printed, or what Git said refusing them.
    async fn output_of(&self, directory: &Path, args: &[&str]) -> Result<String, String> {
        let output = self
            .command_with_timeout(directory, args, self.mutation_timeout)
            .await?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }

    pub(super) async fn list_remotes(&self, directory: &Path) -> Result<Vec<GitRemote>, String> {
        let output = self
            .command(
                directory,
                &["config", "--null", "--get-regexp", r"^remote\..*\.url$"],
            )
            .await?;
        // Git answers 1 where no remote is configured at all.
        if !output.status.success() {
            return if output.status.code() == Some(1) {
                Ok(Vec::new())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
            };
        }
        let mut remotes = Vec::new();
        for entry in output.stdout.split(|byte| *byte == 0) {
            let entry = String::from_utf8_lossy(entry);
            let Some((key, url)) = entry.split_once('\n') else {
                continue;
            };
            let Some(name) = key
                .strip_prefix("remote.")
                .and_then(|key| key.strip_suffix(".url"))
            else {
                continue;
            };
            if remotes.iter().any(|remote: &GitRemote| remote.name == name) {
                continue;
            }
            remotes.push(GitRemote {
                name: name.to_owned(),
                url: crate::source_control::without_credentials(url.trim()).into_owned(),
            });
        }
        Ok(remotes)
    }

    pub(super) async fn local_status(
        &self,
        directory: &Path,
    ) -> Result<LocalWorkingTreeStatus, String> {
        let output = self
            .command_with_timeout(
                directory,
                &[
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "-z",
                    "--untracked-files=all",
                ],
                self.mutation_timeout,
            )
            .await?;
        if !output.status.success() {
            return Err(format!(
                "Git could not read the Worktree's status: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut status = LocalWorkingTreeStatus::default();
        parse_status(&output.stdout, &mut status);
        let listed = self
            .output_of(
                directory,
                &[
                    "for-each-ref",
                    "--format=%(refname)%1f%(symref)",
                    "refs/remotes",
                    "refs/heads",
                ],
            )
            .await?;
        status.default_base_branch = default_branch(&listed);
        if let Some(default) = &status.default_base_branch {
            let short = default.split_once('/').map_or(default.as_str(), |(_, b)| b);
            status.is_default_branch = status.branch.as_deref() == Some(short);
            if status.head_sha.is_some() {
                status.ahead_of_default_count = self
                    .output_of(
                        directory,
                        &["rev-list", "--count", &format!("{default}..HEAD")],
                    )
                    .await
                    .ok()
                    .and_then(|count| count.trim().parse().ok())
                    .unwrap_or_default();
            }
        }
        Ok(status)
    }

    pub(super) async fn diff_from(
        &self,
        directory: &Path,
        base: &str,
        max_bytes: usize,
    ) -> Result<String, String> {
        let merge_base = self
            .output_of(directory, &["merge-base", base, "HEAD"])
            .await?;
        let diff = self
            .output_of(
                directory,
                &["diff", "--no-color", "--no-ext-diff", merge_base.trim()],
            )
            .await?;
        if diff.len() <= max_bytes {
            return Ok(diff);
        }
        let mut end = max_bytes;
        while !diff.is_char_boundary(end) {
            end -= 1;
        }
        Ok(diff[..end].to_owned())
    }

    pub(super) async fn commits_since(
        &self,
        directory: &Path,
        base: &str,
        max: usize,
    ) -> Result<Vec<CommitSummary>, String> {
        let log = self
            .output_of(
                directory,
                &[
                    "log",
                    "--no-color",
                    &format!("--max-count={max}"),
                    "--format=%H%x1f%s%x1f%b%x1e",
                    &format!("{base}..HEAD"),
                ],
            )
            .await?;
        Ok(log
            .split('\u{1e}')
            .filter_map(|record| {
                let mut fields = record.trim_start_matches('\n').splitn(3, '\u{1f}');
                let sha = fields.next()?.trim();
                (!sha.is_empty()).then(|| CommitSummary {
                    sha: sha.to_owned(),
                    subject: fields.next().unwrap_or_default().to_owned(),
                    body: fields.next().unwrap_or_default().trim().to_owned(),
                })
            })
            .collect())
    }

    /// The commit `reference` names, or none where it names none.
    async fn commit_of(&self, directory: &Path, reference: &str) -> Result<Option<String>, String> {
        self.text(
            directory,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{reference}^{{commit}}"),
            ],
        )
        .await
    }

    /// Whether `ancestor` is an ancestor of `descendant`, or the same.
    async fn leads_to(
        &self,
        directory: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, String> {
        let output = self
            .command(
                directory,
                &["merge-base", "--is-ancestor", ancestor, descendant],
            )
            .await?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
        }
    }

    /// Whether the Worktree at `root` has changes to tracked files.
    async fn has_tracked_changes(&self, root: &Path) -> Result<bool, String> {
        Ok(!self
            .output_of(root, &["status", "--porcelain", "--untracked-files=no"])
            .await?
            .trim()
            .is_empty())
    }

    /// Sets `key` to `value` in the Repository's own configuration.
    async fn configure(&self, directory: &Path, key: &str, value: &str) -> Result<(), String> {
        self.mutate(directory, &["config", "--local", key, value])
            .await
    }

    /// Fetches `refspec` from `remote`, asking no one anything — as a Clone
    /// does — so a credential it cannot find fails it at once.
    async fn fetch(&self, directory: &Path, remote: &str, refspec: &str) -> Result<(), String> {
        let ssh = self.unasking_ssh(directory).await;
        let output = self
            .run(
                directory,
                &["fetch", "--no-tags", "--quiet", remote, refspec],
                self.mutation_timeout,
                None,
                &cloning::unasking_environment(ssh.as_deref()),
            )
            .await
            .map_err(String::from)?;
        if output.status.success() {
            return Ok(());
        }
        // Git may name the remote's URL, credential and all.
        Err(String::from_utf8_lossy(&output.stderr)
            .split_whitespace()
            .map(|word| crate::source_control::without_credentials(word).into_owned())
            .collect::<Vec<_>>()
            .join(" "))
    }

    /// The pull request `branch` was checked out for, where it was.
    pub(super) async fn pinned(
        &self,
        directory: &Path,
        branch: &str,
    ) -> Result<Option<CheckedOutPullRequest>, String> {
        let read = |name: &str| format!("branch.{branch}.{name}");
        let number = self
            .text(
                directory,
                &["config", "--local", "--get", &read("shaman-pull-request")],
            )
            .await?
            .and_then(|number| number.parse().ok());
        let remote = self
            .text(
                directory,
                &[
                    "config",
                    "--local",
                    "--get",
                    &read("shaman-pull-request-remote"),
                ],
            )
            .await?;
        Ok(number
            .zip(remote)
            .map(|(number, remote)| CheckedOutPullRequest { remote, number }))
    }

    pub(super) async fn check_out_pull_request(
        &self,
        repository: &Repository,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        // Whoever opened the pull request named its branches, so neither may
        // read as an option of a Git command it is an argument of.
        for branch in [&plan.head_branch, &plan.base_branch] {
            let sound = !branch.starts_with('-')
                && self
                    .command(
                        directory,
                        &["check-ref-format", &format!("refs/heads/{branch}")],
                    )
                    .await
                    .map_err(failed)?
                    .status
                    .success();
            if !sound {
                return Err(failed(format!(
                    "The pull request's branch {branch:?} is none Git can check out"
                )));
            }
        }
        if let PullRequestCheckoutPlace::Local { root } = &plan.place
            && self.has_tracked_changes(root).await.map_err(failed)?
        {
            return Err(PullRequestCheckoutRefusal::TrackedChanges);
        }
        let fetched = fetched_ref(plan.number);
        self.fetch(
            directory,
            &plan.base_remote,
            &format!("+refs/pull/{}/head:{fetched}", plan.number),
        )
        .await
        .map_err(|why| failed(format!("Git could not fetch the pull request: {why}")))?;
        let head = self
            .commit_of(directory, &fetched)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("The pull request's head was not fetched".to_owned()))?;
        if let PullRequestPush::Remote { remote } = &plan.push {
            // Its head branch, tracked as its own, where it still stands.
            let _ = self
                .fetch(
                    directory,
                    remote,
                    &format!(
                        "+refs/heads/{0}:refs/remotes/{remote}/{0}",
                        plan.head_branch
                    ),
                )
                .await;
        }
        let existing = self.branch_names(directory).await.map_err(failed)?;
        let owned = self
            .pinned(directory, &plan.head_branch)
            .await
            .map_err(failed)?
            .is_some_and(|pinned| {
                pinned.number == plan.number && pinned.remote == plan.base_remote
            });
        let branch = pull_request_branch(
            plan.number,
            &plan.head_branch,
            plan.same_repository,
            &existing,
            |_| owned,
        );
        let exists = existing.contains(&branch);
        let checked_out = match &plan.place {
            PullRequestCheckoutPlace::Local { root } => {
                self.switch_locally(root, &branch, &head, exists).await?
            }
            PullRequestCheckoutPlace::Worktree { fragment } => {
                self.check_out_in_worktree(repository, &branch, &head, exists, fragment)
                    .await?
            }
        };
        self.configure_pull_request_branch(directory, &branch, plan)
            .await
            .map_err(failed)?;
        Ok(checked_out)
    }

    /// Switches the Worktree at `root` to `branch`, made at `head` where it
    /// does not exist, and moved forward to it where nothing is lost.
    async fn switch_locally(
        &self,
        root: &Path,
        branch: &str,
        head: &str,
        exists: bool,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        let ran = |output: Output| {
            if output.status.success() {
                Ok(())
            } else {
                Err(checkout_refusal(&String::from_utf8_lossy(&output.stderr)))
            }
        };
        let run = |args: Vec<String>| async move {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            self.command_with_timeout(root, &args, self.mutation_timeout)
                .await
                .map_err(PullRequestCheckoutRefusal::Failed)
        };
        if exists {
            ran(run(vec!["switch".into(), "--quiet".into(), branch.into()]).await?)?;
        } else {
            ran(run(vec![
                "switch".into(),
                "--quiet".into(),
                "--no-track".into(),
                "-c".into(),
                branch.into(),
                head.into(),
            ])
            .await?)?;
        }
        let is_on_pr_head = self
            .advance(root, branch, head, true)
            .await
            .map_err(PullRequestCheckoutRefusal::Failed)?;
        Ok(PullRequestCheckedOut {
            root: root.to_owned(),
            branch: branch.to_owned(),
            head_sha: head.to_owned(),
            is_on_pr_head,
            reused_worktree: false,
        })
    }

    /// Moves `branch` forward to `head` where it is behind it and nothing
    /// would be lost — checked out at `root`, by a fast-forward merge there
    /// where `checked_out` and its Worktree is clean — answering whether it
    /// stands at `head` after.
    async fn advance(
        &self,
        root: &Path,
        branch: &str,
        head: &str,
        checked_out: bool,
    ) -> Result<bool, String> {
        let reference = format!("refs/heads/{branch}");
        let Some(tip) = self.commit_of(root, &reference).await? else {
            return Ok(false);
        };
        if tip == head {
            return Ok(true);
        }
        if !self.leads_to(root, &tip, head).await? {
            // Local commits the pull request does not have: left as they are.
            return Ok(false);
        }
        if checked_out {
            if self.has_tracked_changes(root).await? {
                return Ok(false);
            }
            let merged = self
                .command_with_timeout(
                    root,
                    &["merge", "--ff-only", "--quiet", head],
                    self.mutation_timeout,
                )
                .await?;
            return Ok(merged.status.success());
        }
        self.mutate(root, &["update-ref", &reference, head, &tip])
            .await?;
        Ok(true)
    }

    /// Checks `branch` out in a Managed Worktree: the linked Worktree that
    /// has it checked out already, moved forward where nothing is lost, or a
    /// new one named `fragment`, numbered until free.
    async fn check_out_in_worktree(
        &self,
        repository: &Repository,
        branch: &str,
        head: &str,
        exists: bool,
        fragment: &str,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        let root = managed_root(repository).map_err(failed)?.clone();
        let entries = self.listed_worktrees(repository).await.map_err(failed)?;
        let main = canonical_checkout_path(&root);
        let holding = entries.iter().find(|entry| {
            matches!(
                &entry.revision,
                Some(CheckoutRevision::Branch { name, .. }) if name == branch
            )
        });
        if let Some(entry) = holding {
            if entry.bare || canonical_checkout_path(&entry.root) == main {
                return Err(PullRequestCheckoutRefusal::CheckedOutInMain {
                    root: entry.root.clone(),
                });
            }
            let is_on_pr_head = self
                .advance(&entry.root, branch, head, true)
                .await
                .map_err(failed)?;
            return Ok(PullRequestCheckedOut {
                root: entry.root.clone(),
                branch: branch.to_owned(),
                head_sha: head.to_owned(),
                is_on_pr_head,
                reused_worktree: true,
            });
        }
        let is_on_pr_head = if exists {
            self.advance(&root, branch, head, false)
                .await
                .map_err(failed)?
        } else {
            self.mutate(&root, &["branch", "--no-track", branch, head])
                .await
                .map_err(failed)?;
            true
        };
        ensure_managed_container(&root, &repository.metadata_directory).map_err(failed)?;
        let container = root.join(MANAGED_WORKTREE_DIRECTORY);
        let destination = naming::numbered(fragment)
            .map(|name| container.join(name))
            .find(|path| std::fs::symlink_metadata(path).is_err())
            .ok_or_else(|| failed("No free name is left for the Worktree".to_owned()))?;
        let destination_text = destination
            .to_str()
            .ok_or_else(|| failed("The Worktree's path is not text Git can take".to_owned()))?;
        self.mutate(
            &root,
            &["worktree", "add", "--quiet", destination_text, branch],
        )
        .await
        .map_err(|why| failed(format!("Git could not add the Worktree: {why}")))?;
        let pointer = std::fs::read_to_string(destination.join(".git"))
            .map_err(|e| failed(format!("Cannot read the new Worktree: {e}")))?;
        let metadata = pointer
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("gitdir: ")
            .map(PathBuf::from)
            .ok_or_else(|| failed("The new Worktree names no registration".to_owned()))?;
        mark_managed(&metadata).map_err(failed)?;
        Ok(PullRequestCheckedOut {
            root: crate::paths::canonical(&destination).unwrap_or(destination),
            branch: branch.to_owned(),
            head_sha: head.to_owned(),
            is_on_pr_head,
            reused_worktree: false,
        })
    }

    /// Records on `branch` the pull request it is for, its base, and where
    /// `git push` from it goes.
    async fn configure_pull_request_branch(
        &self,
        directory: &Path,
        branch: &str,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<(), String> {
        let key = |name: &str| format!("branch.{branch}.{name}");
        self.configure(
            directory,
            &key("shaman-pull-request"),
            &plan.number.to_string(),
        )
        .await?;
        self.configure(
            directory,
            &key("shaman-pull-request-remote"),
            &plan.base_remote,
        )
        .await?;
        self.configure(directory, &key("shaman-base-branch"), &plan.base_branch)
            .await?;
        let merge = format!("refs/heads/{}", plan.head_branch);
        match &plan.push {
            PullRequestPush::Remote { remote } => {
                self.configure(directory, &key("remote"), remote).await?;
                self.configure(directory, &key("merge"), &merge).await?;
            }
            PullRequestPush::Url { url } => {
                self.configure(directory, &key("remote"), url).await?;
                self.configure(directory, &key("pushRemote"), url).await?;
                self.configure(directory, &key("merge"), &merge).await?;
            }
            PullRequestPush::ReadOnly => {
                // Nothing it was set to push to before stands: Git answers 5
                // where there was nothing to unset.
                for name in ["pushRemote", "remote", "merge"] {
                    let _ = self
                        .command(directory, &["config", "--local", "--unset", &key(name)])
                        .await;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_v2_status_is_read_entry_by_entry() {
        let raw = [
            "# branch.oid 0123456789abcdef0123456789abcdef01234567",
            "# branch.head feature",
            "# branch.upstream origin/feature",
            "# branch.ab +2 -1",
            "1 M. N... 100644 100644 100644 aaa bbb staged.rs",
            "1 .M N... 100644 100644 100644 aaa bbb changed file.rs",
            "1 MM N... 100644 100644 100644 aaa bbb both.rs",
            "2 R. N... 100644 100644 100644 aaa bbb R100 new.rs",
            "old.rs",
            "u UU N... 100644 100644 100644 100644 aaa bbb ccc conflict.rs",
            "? notes.txt",
            "",
        ]
        .join("\0");
        let mut status = LocalWorkingTreeStatus::default();
        parse_status(raw.as_bytes(), &mut status);
        assert_eq!(status.branch.as_deref(), Some("feature"));
        assert_eq!(status.upstream_ref.as_deref(), Some("origin/feature"));
        assert_eq!((status.ahead_count, status.behind_count), (2, 1));
        let paths = |files: &[WorkingTreeFile]| {
            files
                .iter()
                .map(|file| format!("{}:{}", file.change, file.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(&status.staged),
            ["M:staged.rs", "M:both.rs", "R:new.rs"]
        );
        assert_eq!(
            paths(&status.unstaged),
            ["M:changed file.rs", "M:both.rs", "U:conflict.rs"]
        );
        assert_eq!(status.untracked, ["notes.txt"]);
    }

    #[test]
    fn an_unborn_detached_worktree_names_no_branch_or_head() {
        let raw = "# branch.oid (initial)\0# branch.head (detached)\0";
        let mut status = LocalWorkingTreeStatus::default();
        parse_status(raw.as_bytes(), &mut status);
        assert_eq!(status.branch, None);
        assert_eq!(status.head_sha, None);
    }

    #[test]
    fn the_default_branch_is_upstream_s_first() {
        let listed = |lines: &[&str]| lines.join("\n");
        assert_eq!(
            default_branch(&listed(&[
                "refs/heads/main\u{1f}",
                "refs/remotes/origin/HEAD\u{1f}refs/remotes/origin/main",
                "refs/remotes/upstream/HEAD\u{1f}refs/remotes/upstream/trunk",
            ]))
            .as_deref(),
            Some("upstream/trunk")
        );
        assert_eq!(
            default_branch(&listed(&[
                "refs/heads/main\u{1f}",
                "refs/remotes/origin/master\u{1f}",
            ]))
            .as_deref(),
            Some("origin/master")
        );
        assert_eq!(
            default_branch(&listed(&[
                "refs/remotes/origin/HEAD\u{1f}refs/remotes/origin/main",
                "refs/remotes/upstream/main\u{1f}",
            ]))
            .as_deref(),
            Some("upstream/main")
        );
        assert_eq!(
            default_branch(&listed(&["refs/heads/main\u{1f}"])).as_deref(),
            Some("main")
        );
        assert_eq!(default_branch(&listed(&["refs/heads/dev\u{1f}"])), None);
    }

    #[test]
    fn a_refusal_names_untracked_files_in_the_way() {
        assert!(matches!(
            checkout_refusal(
                "error: The following untracked working tree files would be overwritten by \
                 checkout:\n\tREADME.md"
            ),
            PullRequestCheckoutRefusal::UntrackedCollision(_)
        ));
        assert_eq!(
            checkout_refusal("fatal: something else"),
            PullRequestCheckoutRefusal::Failed("fatal: something else".into())
        );
    }
}
