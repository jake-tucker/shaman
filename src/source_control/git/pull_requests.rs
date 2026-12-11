//! A Worktree's status, its Repository's remotes, and a pull request's head
//! fetched from its base remote and checked out — locally, or in a Managed
//! Worktree of its own — as Git reads and does them. A fetch moves refs no
//! Worktree stands on and needs no guard; a checkout moves branches and
//! Worktrees, under its Repository's mutation guard, which its caller holds,
//! and puts back what it made where it fails part way.
use std::cmp::Reverse;

use super::*;
use crate::protocol::BASE_BRANCHES_LISTED;
use crate::source_control::{
    BranchStanding, CheckedOutPullRequest, CommitSummary, FetchedPullRequest, GitRemote,
    LocalWorkingTreeStatus, PullRequestCheckedOut, PullRequestCheckoutPlace,
    PullRequestCheckoutPlan, PullRequestCheckoutRefusal, PullRequestPush, WorkingIn, naming,
};

/// The ref the head of `remote`'s pull request `number` is fetched into,
/// private to Shaman.
fn fetched_ref(remote: &str, number: u64) -> String {
    format!("refs/shaman/pull/{remote}/{number}")
}

/// What Git is run with where what it says is read for what it means, so it
/// says it in the words [`checkout_refusal`] knows whatever its user speaks.
const SPEAKS_ENGLISH: [(&str, &str); 2] = [("LC_ALL", "C"), ("LANGUAGE", "")];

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
            Some(b'1') => (EntryKind::Ordinary, 8),
            Some(b'2') => (EntryKind::Renamed, 9),
            Some(b'u') => (EntryKind::Unmerged, 10),
            Some(b'?') => {
                status
                    .untracked
                    .extend(field.strip_prefix("? ").map(str::to_owned));
                continue;
            }
            _ => continue,
        };
        let parts = field.splitn(path_at + 1, ' ').collect::<Vec<_>>();
        let (Some(codes), Some(path)) = (parts.get(1), parts.get(path_at)) else {
            continue;
        };
        let file = |change| WorkingTreeFile {
            path: (*path).to_owned(),
            change,
        };
        match kind {
            EntryKind::Unmerged => {
                status.unstaged.push(file(WorkingTreeChange::Unmerged));
                continue;
            }
            // The path it was renamed from follows as a field of its own.
            EntryKind::Renamed => at += 1,
            EntryKind::Ordinary => {}
        }
        let mut codes = codes.chars();
        status
            .staged
            .extend(codes.next().and_then(change_of).map(file));
        status
            .unstaged
            .extend(codes.next().and_then(change_of).map(file));
    }
}

/// How one entry of a porcelain status is laid out.
#[derive(Clone, Copy)]
enum EntryKind {
    Ordinary,
    Renamed,
    Unmerged,
}

/// The change `letter` says, or none where it says there is none.
pub(super) fn change_of(letter: char) -> Option<WorkingTreeChange> {
    Some(match letter {
        '.' => return None,
        'M' => WorkingTreeChange::Modified,
        'A' => WorkingTreeChange::Added,
        'D' => WorkingTreeChange::Deleted,
        'R' => WorkingTreeChange::Renamed,
        'C' => WorkingTreeChange::Copied,
        'T' => WorkingTreeChange::TypeChanged,
        'U' => WorkingTreeChange::Unmerged,
        _ => WorkingTreeChange::Unknown,
    })
}

/// One ref as `for-each-ref` lists it.
pub(super) struct ListedRef {
    /// Whether the Worktree listing it has it checked out.
    pub(super) checked_out: bool,
    pub(super) name: String,
    pub(super) commit: String,
    upstream: Option<String>,
    /// The ref it points to, where it is symbolic.
    points_to: Option<String>,
    /// When its commit was made, in seconds since the epoch, where that was
    /// asked: none otherwise.
    committed_at: Option<i64>,
}

/// How `for-each-ref` spells a [`ListedRef`], but for when it was committed to.
const REF: &str = "%(HEAD)%1f%(refname)%1f%(objectname)%1f%(upstream:short)%1f%(symref)";

fn listed_refs(listed: &str) -> Vec<ListedRef> {
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            let some = |field: &str| (!field.is_empty()).then(|| field.to_owned());
            Some(ListedRef {
                checked_out: fields.next()? == "*",
                name: fields.next()?.to_owned(),
                commit: fields.next()?.to_owned(),
                upstream: fields.next().and_then(some),
                points_to: fields.next().and_then(some),
                committed_at: fields.next().and_then(|at| at.parse().ok()),
            })
        })
        .collect()
}

/// The branch `default`, a Repository's default branch as
/// [`default_branch`] names it, is called in its own repository.
pub(super) fn short_name(default: &str) -> &str {
    default.split_once('/').map_or(default, |(_, short)| short)
}

/// The Repository's default branch, from its remote-tracking and local refs:
/// `upstream`'s — the branch its `HEAD` names, else its `main` or `master` —
/// else `origin`'s alike, else a local `main` or `master`.
pub(super) fn default_branch(refs: &[ListedRef]) -> Option<String> {
    let has = |name: &str| refs.iter().any(|reference| reference.name == name);
    for remote in ["upstream", "origin"] {
        let head = format!("refs/remotes/{remote}/HEAD");
        if let Some(short) = refs
            .iter()
            .find(|reference| reference.name == head)
            .and_then(|reference| reference.points_to.as_deref())
            .and_then(|points_to| points_to.strip_prefix("refs/remotes/"))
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

/// What the bots that open pull requests of their own name their branches
/// under.
const BOTS: [&str; 5] = [
    "dependabot/",
    "renovate/",
    "renovate-bot/",
    "snyk-fix-",
    "snyk-upgrade-",
];

/// Whether a bot keeps the branch `name`, by what it is named under.
fn kept_by_a_bot(name: &str) -> bool {
    BOTS.into_iter().any(|bot| name.starts_with(bot))
}

/// The branches a pull request may merge into: those of the remote the default
/// branch `default` is of, or the local ones where it is of none. The default is
/// first, then the rest by how lately each was committed to, those a bot keeps
/// after all the others: of more than are listed, what is left out is what is
/// least likely to be merged into.
fn base_branches(refs: &[ListedRef], default: Option<&str>) -> Vec<String> {
    let Some(default) = default else {
        return Vec::new();
    };
    let short = short_name(default);
    let under = match default.split_once('/') {
        Some((remote, _)) => format!("refs/remotes/{remote}/"),
        None => "refs/heads/".to_owned(),
    };
    let mut rest = refs
        .iter()
        .filter(|reference| reference.points_to.is_none())
        .filter_map(|reference| {
            let name = reference.name.strip_prefix(&under)?;
            Some((kept_by_a_bot(name), Reverse(reference.committed_at), name))
        })
        .filter(|(.., name)| *name != short)
        .collect::<Vec<_>>();
    rest.sort_unstable();
    std::iter::once(short)
        .chain(rest.into_iter().map(|(.., name)| name))
        .take(BASE_BRANCHES_LISTED)
        .map(str::to_owned)
        .collect()
}

impl GitSourceControl {
    /// What `args` printed, or what Git said refusing them.
    pub(super) async fn output_of(
        &self,
        directory: &Path,
        args: &[&str],
    ) -> Result<String, String> {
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
                "Git could not read the worktree's status: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut status = LocalWorkingTreeStatus::default();
        parse_status(&output.stdout, &mut status);
        let listed = self.dated_refs(directory).await?;
        status.default_base_branch = default_branch(&listed);
        status.base_branches = base_branches(&listed, status.default_base_branch.as_deref());
        if let Some(default) = &status.default_base_branch {
            status.is_default_branch = status.branch.as_deref() == Some(short_name(default));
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

    /// Every local and remote-tracking branch, read from the refs alone.
    pub(super) async fn listed_refs(&self, directory: &Path) -> Result<Vec<ListedRef>, String> {
        self.refs_as(directory, REF).await
    }

    /// [`Self::listed_refs`], and when each was last committed to, which reads
    /// the commit of every one.
    async fn dated_refs(&self, directory: &Path) -> Result<Vec<ListedRef>, String> {
        self.refs_as(directory, &format!("{REF}%1f%(committerdate:unix)"))
            .await
    }

    async fn refs_as(&self, directory: &Path, format: &str) -> Result<Vec<ListedRef>, String> {
        let format = format!("--format={format}");
        let args = ["for-each-ref", &format, "refs/remotes", "refs/heads"];
        Ok(listed_refs(&self.output_of(directory, &args).await?))
    }

    /// What the Worktree `directory` is in stands on, read from its refs
    /// alone, however many files it holds.
    pub(super) async fn standing(&self, directory: &Path) -> Result<BranchStanding, String> {
        let listed = self.listed_refs(directory).await?;
        let Some(on) = listed.iter().find(|reference| reference.checked_out) else {
            return Ok(BranchStanding::default());
        };
        let branch = on.name.strip_prefix("refs/heads/").map(str::to_owned);
        Ok(BranchStanding {
            is_default_branch: default_branch(&listed)
                .is_some_and(|default| branch.as_deref() == Some(short_name(&default))),
            branch,
            head_sha: Some(on.commit.clone()),
            upstream_ref: on.upstream.clone(),
        })
    }

    pub(super) async fn diff_from(
        &self,
        directory: &Path,
        base: &str,
        max_bytes: usize,
    ) -> Result<String, String> {
        let base = self.base_commit(directory, base).await?;
        let merge_base = self
            .output_of(
                directory,
                &["merge-base", "--end-of-options", &base, "HEAD"],
            )
            .await?;
        let diff = self
            .output_of(
                directory,
                &["diff", "--no-color", "--no-ext-diff", merge_base.trim()],
            )
            .await?;
        Ok(diff[..diff.floor_char_boundary(max_bytes)].to_owned())
    }

    pub(super) async fn commits_since(
        &self,
        directory: &Path,
        base: &str,
        max: usize,
    ) -> Result<Vec<CommitSummary>, String> {
        let base = self.base_commit(directory, base).await?;
        let log = self
            .output_of(
                directory,
                &[
                    "log",
                    "--no-color",
                    &format!("--max-count={max}"),
                    "--format=%H%x1f%s%x1f%b%x1e",
                    "--end-of-options",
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

    /// The commit `base`, a revision its caller names, stands for: refused
    /// where Git would read it as an option or knows none by it, so only a
    /// commit's own name goes on to any other command.
    pub(super) async fn base_commit(&self, directory: &Path, base: &str) -> Result<String, String> {
        let commit = if no_option(base) {
            self.commit_of(directory, base).await?
        } else {
            None
        };
        commit.ok_or_else(|| format!("{base:?} names no commit here"))
    }

    /// The commit `reference` names, or none where it names none.
    pub(super) async fn commit_of(
        &self,
        directory: &Path,
        reference: &str,
    ) -> Result<Option<String>, String> {
        self.text(
            directory,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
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
    pub(super) async fn configure(
        &self,
        directory: &Path,
        key: &str,
        value: &str,
    ) -> Result<(), String> {
        self.mutate(directory, &["config", "--local", key, value])
            .await
    }
}

/// Whether Git may take `name` — a remote's, or one a pull request's author
/// chose — as an argument of its own, and not as an option.
pub(super) fn no_option(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
}

/// What Git's configuration says of one local branch, as far as a pull
/// request checked out on it is concerned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct BranchSettings {
    pub(super) remote: Option<String>,
    pub(super) push_remote: Option<String>,
    pub(super) merge: Option<String>,
    pub(super) base_branch: Option<String>,
    pub(super) pull_request: Option<u64>,
    pull_request_remote: Option<String>,
    /// Where the pull request's head stood when the branch was last moved to
    /// it.
    published: Option<String>,
}

const REMOTE: &str = "remote";
const PUSH_REMOTE: &str = "pushRemote";
const MERGE: &str = "merge";
pub(super) const BASE_BRANCH: &str = "shaman-base-branch";
const PULL_REQUEST: &str = "shaman-pull-request";
const PULL_REQUEST_REMOTE: &str = "shaman-pull-request-remote";
const PULL_REQUEST_HEAD: &str = "shaman-pull-request-head";

impl BranchSettings {
    /// The value of the branch's `name`, as Git holds it.
    fn value(&self, name: &str) -> Option<String> {
        match name {
            REMOTE => self.remote.clone(),
            PUSH_REMOTE => self.push_remote.clone(),
            MERGE => self.merge.clone(),
            BASE_BRANCH => self.base_branch.clone(),
            PULL_REQUEST => self.pull_request.map(|number| number.to_string()),
            PULL_REQUEST_REMOTE => self.pull_request_remote.clone(),
            PULL_REQUEST_HEAD => self.published.clone(),
            _ => None,
        }
    }

    fn set(&mut self, name: &str, value: Option<String>) {
        // Git answers a variable's name lower-cased, however it was written.
        match name.to_ascii_lowercase().as_str() {
            "remote" => self.remote = value,
            "pushremote" => self.push_remote = value,
            "merge" => self.merge = value,
            BASE_BRANCH => self.base_branch = value,
            PULL_REQUEST => self.pull_request = value.and_then(|number| number.parse().ok()),
            PULL_REQUEST_REMOTE => self.pull_request_remote = value,
            PULL_REQUEST_HEAD => self.published = value,
            _ => {}
        }
    }

    fn checked_out(&self) -> Option<CheckedOutPullRequest> {
        Some(CheckedOutPullRequest {
            number: self.pull_request?,
            remote: self.pull_request_remote.clone()?,
        })
    }

    /// Whether the branch was checked out for the pull request `plan` is of.
    fn is_of(&self, plan: &PullRequestCheckoutPlan) -> bool {
        self.pull_request == Some(plan.number)
            && self.pull_request_remote.as_deref() == Some(&plan.base_remote)
    }

    /// Whether the branch tracks the head branch of `plan`'s pull request in
    /// its base repository.
    fn tracks_head_of(&self, plan: &PullRequestCheckoutPlan) -> bool {
        self.remote.as_deref() == Some(&plan.base_remote)
            && self.merge.as_deref() == Some(&format!("refs/heads/{}", plan.head_branch))
    }

    /// Whether what is pushed from the branch goes where `plan` pushes.
    fn pushes_as(&self, plan: &PullRequestCheckoutPlan) -> bool {
        let target = match &plan.push {
            PullRequestPush::Remote { remote } => remote,
            PullRequestPush::Url { url } => url,
            PullRequestPush::ReadOnly => return false,
        };
        self.push_remote.as_ref().or(self.remote.as_ref()) == Some(target)
            && self.merge.as_deref() == Some(&format!("refs/heads/{}", plan.head_branch))
    }
}

/// The local branch `plan`'s pull request is checked out onto, beside the
/// `existing` branches: its head branch's own name, or else
/// `pr/<number>-<head branch>`, numbered until free. A branch that exists is
/// taken only where it is the pull request's already — checked out for it, or
/// named as a head in the base repository is and for no other pull request,
/// unless it tracks that very head — so one that merely shares the name is
/// left to whoever made it.
fn local_branch(
    plan: &PullRequestCheckoutPlan,
    existing: &[String],
    settings: &HashMap<String, BranchSettings>,
) -> Option<String> {
    let aside = format!("pr/{}-{}", plan.number, plan.head_branch);
    std::iter::once(plan.head_branch.clone())
        .chain(naming::numbered(&aside))
        .find(|name| {
            if !existing.contains(name) {
                return branches::branch_available(existing, name);
            }
            let settings = settings.get(name).cloned().unwrap_or_default();
            settings.is_of(plan)
                || (plan.same_repository
                    && *name == plan.head_branch
                    && (settings.pull_request.is_none() || settings.tracks_head_of(plan)))
        })
}

/// What one checkout made or moved that was not there before it, to be put
/// back where it fails part way: never anything it found.
#[derive(Default)]
struct Made {
    /// The branch it made, and the commit it made it at.
    branch: Option<(String, String)>,
    /// Where it had Git add a Worktree, and on which branch.
    worktree: Option<(PathBuf, String)>,
    /// The Worktree it switched, and where that stood.
    switched: Option<(PathBuf, Standing)>,
    /// What it configured of a branch it found, as it was before.
    configured: Vec<(String, Option<String>)>,
}

/// Where a Worktree stands: on a branch, or at a commit.
enum Standing {
    Branch(String),
    Commit(String),
}

/// A branch a pull request is checked out on, as the checkout found or made
/// it.
struct Target<'a> {
    branch: &'a str,
    head: &'a str,
    exists: bool,
    /// Commits known to have been published as the pull request's head, so a
    /// branch holding nothing past one holds nothing of its own.
    published: Vec<String>,
}

impl GitSourceControl {
    /// Refuses `plan` where a name in it is one Git could read as anything
    /// but what it is: whoever opened the pull request named its branches.
    async fn refuse_unsound(
        &self,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<(), PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        for branch in [&plan.head_branch, &plan.base_branch] {
            let sound = no_option(branch)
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
                    "the pull request's branch {branch:?} is none Git can check out"
                )));
            }
        }
        let remotes = [Some(&plan.base_remote), plan.push.remote()];
        if let Some(remote) = remotes
            .into_iter()
            .flatten()
            .find(|remote| !no_option(remote))
        {
            return Err(failed(format!("{remote:?} is no remote Git can fetch")));
        }
        Ok(())
    }

    /// What the Repository's own configuration says of each of its branches.
    pub(super) async fn branch_settings(
        &self,
        directory: &Path,
    ) -> Result<HashMap<String, BranchSettings>, String> {
        let output = self
            .command(
                directory,
                &[
                    "config",
                    "--local",
                    "--null",
                    "--get-regexp",
                    r"^branch\..*\.(remote|pushremote|merge|shaman-.*)$",
                ],
            )
            .await?;
        // Git answers 1 where nothing matches.
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        let mut branches: HashMap<String, BranchSettings> = HashMap::new();
        for entry in output.stdout.split(|byte| *byte == 0) {
            let entry = String::from_utf8_lossy(entry);
            let Some((key, value)) = entry.split_once('\n') else {
                continue;
            };
            if let Some((branch, name)) = key
                .strip_prefix("branch.")
                .and_then(|key| key.rsplit_once('.'))
            {
                branches
                    .entry(branch.to_owned())
                    .or_default()
                    .set(name, Some(value.to_owned()));
            }
        }
        Ok(branches)
    }

    /// Fetches `refspec` from `remote`, asking no one anything — as a Clone
    /// does — so a credential it cannot find fails it at once.
    pub(super) async fn fetch(
        &self,
        directory: &Path,
        remote: &str,
        refspec: &str,
    ) -> Result<(), String> {
        let environment = self.unasking(directory).await;
        let environment = environment
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect::<Vec<_>>();
        let mut args = cloning::NO_COMMAND_TRANSPORT.to_vec();
        args.extend(["fetch", "--no-tags", "--quiet", "--", remote, refspec]);
        let output = self
            .run(directory, &args, self.mutation_timeout, None, &environment)
            .await
            .map_err(String::from)?;
        if output.status.success() {
            return Ok(());
        }
        // Git may name the remote's URL, credential and all.
        let said = String::from_utf8_lossy(&output.stderr)
            .split_whitespace()
            .map(|word| crate::source_control::without_credentials(word).into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let left_out = if programs::is_trusting() {
            Vec::new()
        } else {
            self.of_remotes_left_out(directory).await
        };
        Err(if left_out.is_empty() {
            said
        } else {
            format!(
                "{said} (the repository's own {} is not used here)",
                left_out.join(", ")
            )
        })
    }

    /// The pull request `branch` was checked out for, where it was.
    pub(super) async fn pinned(
        &self,
        directory: &Path,
        branch: &str,
    ) -> Result<Option<CheckedOutPullRequest>, String> {
        Ok(self
            .branch_settings(directory)
            .await?
            .get(branch)
            .and_then(BranchSettings::checked_out))
    }

    /// Fetches the pull request's head into a ref of Shaman's own, and its
    /// head branch where that is a remote's to track. It moves nothing a
    /// Worktree stands on, so it needs no guard, however long it takes.
    pub(super) async fn fetch_head(
        &self,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<FetchedPullRequest, PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        self.refuse_unsound(directory, plan).await?;
        let private = fetched_ref(&plan.base_remote, plan.number);
        let tracking = plan
            .push
            .remote()
            .map(|remote| format!("refs/remotes/{remote}/{}", plan.head_branch));
        // Where its head was last seen standing, before either ref moves on.
        let mut published = Vec::new();
        for reference in std::iter::once(&private).chain(&tracking) {
            published.extend(self.commit_of(directory, reference).await.map_err(failed)?);
        }
        self.fetch(
            directory,
            &plan.base_remote,
            &format!("+refs/pull/{}/head:{private}", plan.number),
        )
        .await
        .map_err(|why| failed(format!("Git could not fetch the pull request: {why}")))?;
        published.push(self.fetched_head(directory, plan).await?);
        if let (Some(remote), Some(tracking)) = (plan.push.remote(), &tracking) {
            // Best-effort: a head branch deleted since it was merged is none
            // to track.
            if let Err(why) = self
                .fetch(
                    directory,
                    remote,
                    &format!("+refs/heads/{}:{tracking}", plan.head_branch),
                )
                .await
            {
                tracing::debug!("a pull request's head branch was not fetched: {why}");
            }
        }
        Ok(FetchedPullRequest { published })
    }

    /// The commit the last fetch of `plan`'s pull request found its head at.
    async fn fetched_head(
        &self,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<String, PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        self.commit_of(directory, &fetched_ref(&plan.base_remote, plan.number))
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("the pull request's head was not fetched".to_owned()))
    }

    /// Checks `fetched` out as `plan` says, putting back whatever it made
    /// where it fails part way. `working_in` says whether a Session works in
    /// the Worktree at a root, which then is neither switched nor moved.
    pub(super) async fn check_out_pull_request(
        &self,
        repository: &Repository,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
        fetched: &FetchedPullRequest,
        working_in: &WorkingIn<'_>,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        self.refuse_unsound(directory, plan).await?;
        let mut made = Made::default();
        let checked_out = self
            .check_out_making(repository, directory, plan, fetched, working_in, &mut made)
            .await;
        if checked_out.is_err() {
            self.unmake(directory, made).await;
        }
        checked_out
    }

    async fn check_out_making(
        &self,
        repository: &Repository,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
        fetched: &FetchedPullRequest,
        working_in: &WorkingIn<'_>,
        made: &mut Made,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        let existing = self.branch_names(directory).await.map_err(failed)?;
        let settings = self.branch_settings(directory).await.map_err(failed)?;
        let branch = local_branch(plan, &existing, &settings).ok_or_else(|| {
            failed("no free name is left for the pull request's branch".to_owned())
        })?;
        let before = settings.get(&branch).cloned().unwrap_or_default();
        // Read now, not as this checkout fetched it: one that fetched after
        // and was checked out before it left the branch there, and moving it
        // back would undo that.
        let head = self.fetched_head(directory, plan).await?;
        let target = Target {
            branch: &branch,
            head: &head,
            exists: existing.contains(&branch),
            published: fetched
                .published
                .iter()
                .chain(&before.published)
                .cloned()
                .collect(),
        };
        let (root, is_on_pr_head, reused_worktree) = match &plan.place {
            PullRequestCheckoutPlace::Local { root } => {
                if working_in(root) {
                    return Err(PullRequestCheckoutRefusal::Working);
                }
                let on_head = self.switch_locally(root, &target, made).await?;
                (root.clone(), on_head, false)
            }
            PullRequestCheckoutPlace::Worktree { fragment } => {
                self.check_out_in_worktree(repository, &target, fragment, working_in, made)
                    .await?
            }
        };
        // Nothing names a Managed Worktree checked out for a Session that has
        // yet to begin there, and so Reclaim would take it from under whoever
        // is still writing that Session's Prompt.
        if !working_in(&root) {
            self.await_session_in(&root).await.map_err(failed)?;
        }
        let after = self
            .configure_branch(directory, plan, &target, before, is_on_pr_head, made)
            .await
            .map_err(failed)?;
        Ok(PullRequestCheckedOut {
            root,
            branch: branch.clone(),
            is_on_pr_head,
            reused_worktree,
            pushable: after.pushes_as(plan),
        })
    }

    /// Puts back what a checkout that failed part way made, and nothing it
    /// found: as far as it goes, since what failed the one may fail the other,
    /// which the Log then says.
    async fn unmake(&self, directory: &Path, made: Made) {
        let left = |what: &str, why: String| {
            tracing::warn!("a failed pull request checkout left {what} behind: {why}");
        };
        for (key, value) in made.configured.into_iter().rev() {
            let put_back = match &value {
                Some(value) => self.configure(directory, &key, value).await,
                None => {
                    self.mutate(directory, &["config", "--local", "--unset", &key])
                        .await
                }
            };
            if let Err(why) = put_back {
                left(&format!("{key} configured"), why);
            }
        }
        if let Some((root, standing)) = &made.switched {
            let args = match standing {
                Standing::Branch(branch) => vec!["switch", "--quiet", "--", branch],
                Standing::Commit(commit) => vec!["switch", "--quiet", "--detach", commit],
            };
            if let Err(why) = self.mutate(root, &args).await {
                left("the worktree switched", why);
            }
        }
        if let Some((worktree, branch)) = made.worktree.filter(|(path, _)| path.exists())
            && let Some(path) = worktree.to_str()
        {
            // Somebody else may have taken the place just before Git was to,
            // which is then what failed: only one on the branch it was added
            // for is this call's.
            let removed = if self.stands_on(&worktree, &branch).await {
                self.mutate(directory, &["worktree", "remove", "--force", "--", path])
                    .await
            } else {
                Err("what stands there is not what it added".to_owned())
            };
            if let Err(why) = removed {
                left("its worktree", why);
            }
        }
        if let Some((branch, commit)) = &made.branch {
            let reference = format!("refs/heads/{branch}");
            // One a hook committed to since is no longer this call's alone.
            match self.commit_of(directory, &reference).await {
                Ok(Some(tip)) if tip == *commit => {
                    if let Err(why) = self
                        .mutate(directory, &["branch", "--quiet", "-D", "--", branch])
                        .await
                    {
                        left("its branch", why);
                    }
                }
                Ok(None) => {}
                _ => left("its branch", "it moved since".to_owned()),
            }
        }
    }

    /// Switches the Worktree at `root` to the target's branch, made at its
    /// head where it does not exist, answering whether it stands there.
    async fn switch_locally(
        &self,
        root: &Path,
        target: &Target<'_>,
        made: &mut Made,
    ) -> Result<bool, PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        if self.has_tracked_changes(root).await.map_err(failed)? {
            return Err(PullRequestCheckoutRefusal::TrackedChanges);
        }
        let on = self
            .text(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .map_err(failed)?;
        let args = if target.exists {
            vec![
                "switch",
                "--quiet",
                "--no-overwrite-ignore",
                "--",
                target.branch,
            ]
        } else {
            vec![
                "switch",
                "--quiet",
                "--no-track",
                "--no-overwrite-ignore",
                "-c",
                target.branch,
                target.head,
            ]
        };
        if on.as_deref() != Some(target.branch) {
            let standing = match on {
                Some(branch) => Some(Standing::Branch(branch)),
                None => self
                    .commit_of(root, "HEAD")
                    .await
                    .map_err(failed)?
                    .map(Standing::Commit),
            };
            let output = self
                .run(root, &args, self.mutation_timeout, None, &SPEAKS_ENGLISH)
                .await
                .map_err(|unrun| failed(unrun.into()))?;
            // A hook of the user's may fail a switch Git made all the same.
            let now = self
                .text(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .await
                .map_err(failed)?;
            if now.as_deref() == Some(target.branch) {
                made.switched = standing.map(|standing| (root.to_owned(), standing));
                if !target.exists {
                    made.branch = Some((target.branch.to_owned(), target.head.to_owned()));
                }
            }
            if !output.status.success() {
                return Err(checkout_refusal(&String::from_utf8_lossy(&output.stderr)));
            }
        }
        self.advance(root, target, Some(root)).await.map_err(failed)
    }

    /// Moves the target's branch to its head where nothing would be lost:
    /// where it holds no commit but ones already published as the pull
    /// request's, so one its author rewrote is followed too, and — checked out
    /// at `held` — where nothing tracked is changed there. Answers whether it
    /// stands at the head after.
    async fn advance(
        &self,
        directory: &Path,
        target: &Target<'_>,
        held: Option<&Path>,
    ) -> Result<bool, String> {
        let reference = format!("refs/heads/{}", target.branch);
        let Some(tip) = self.commit_of(directory, &reference).await? else {
            return Ok(false);
        };
        if tip == target.head {
            return Ok(true);
        }
        let mut nothing_of_its_own = self.leads_to(directory, &tip, target.head).await?;
        for published in &target.published {
            // One Git no longer holds says nothing.
            nothing_of_its_own = nothing_of_its_own
                || self
                    .leads_to(directory, &tip, published)
                    .await
                    .unwrap_or(false);
        }
        if !nothing_of_its_own {
            return Ok(false);
        }
        let Some(root) = held else {
            self.mutate(directory, &["update-ref", &reference, target.head, &tip])
                .await?;
            return Ok(true);
        };
        // Read again as late as can be: whoever works there by hand is held
        // by no guard, and their other branch is not this one to move.
        if self.has_tracked_changes(root).await? || !self.stands_on(root, target.branch).await {
            return Ok(false);
        }
        // Refuses, moving nothing, rather than write over a file changed
        // since, or one in its way that is untracked, ignored or not.
        self.command_with_timeout(
            root,
            &[
                "switch",
                "--quiet",
                "--no-track",
                "--no-overwrite-ignore",
                "-C",
                target.branch,
                target.head,
            ],
            self.mutation_timeout,
        )
        .await?;
        // Asked of the branch: a hook of the user's may fail a move made.
        let stands_at = self.commit_of(directory, &reference).await?;
        Ok(stands_at.as_deref() == Some(target.head))
    }

    /// Whether the Worktree at `root` has `branch` checked out; not where
    /// Git says nothing of it.
    async fn stands_on(&self, root: &Path, branch: &str) -> bool {
        let root_of = self
            .text(root, &["rev-parse", "--show-toplevel"])
            .await
            .ok()
            .flatten();
        let on = self
            .text(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .ok()
            .flatten();
        root_of.is_some_and(|top| {
            canonical_checkout_path(Path::new(&top)) == canonical_checkout_path(root)
        }) && on.as_deref() == Some(branch)
    }

    /// Checks the target out in a linked Worktree: the one that has its
    /// branch checked out already, moved to its head where nothing is lost
    /// and no Session works there, or a new Managed Worktree named
    /// `fragment`, numbered until free. Answers its root, whether it stands at
    /// the head, and whether it was there already.
    async fn check_out_in_worktree(
        &self,
        repository: &Repository,
        target: &Target<'_>,
        fragment: &str,
        working_in: &WorkingIn<'_>,
        made: &mut Made,
    ) -> Result<(PathBuf, bool, bool), PullRequestCheckoutRefusal> {
        let failed = PullRequestCheckoutRefusal::Failed;
        let root = managed_root(repository).map_err(failed)?.clone();
        let entries = self.listed_worktrees(repository).await.map_err(failed)?;
        let holding = entries.iter().find(|entry| {
            matches!(
                &entry.revision,
                Some(CheckoutRevision::Branch { name, .. }) if name == target.branch
            )
        });
        if let Some(entry) = holding {
            if entry.bare || canonical_checkout_path(&entry.root) == canonical_checkout_path(&root)
            {
                return Err(PullRequestCheckoutRefusal::CheckedOutInMain {
                    root: entry.root.clone(),
                });
            }
            let held = canonical_checkout_path(&entry.root);
            let on_head = if working_in(&held) {
                let reference = format!("refs/heads/{}", target.branch);
                let tip = self.commit_of(&root, &reference).await.map_err(failed)?;
                tip.as_deref() == Some(target.head)
            } else {
                self.advance(&root, target, Some(&entry.root))
                    .await
                    .map_err(failed)?
            };
            return Ok((held, on_head, true));
        }
        let on_head = if target.exists {
            self.advance(&root, target, None).await.map_err(failed)?
        } else {
            self.mutate(
                &root,
                &["branch", "--no-track", "--", target.branch, target.head],
            )
            .await
            .map_err(failed)?;
            made.branch = Some((target.branch.to_owned(), target.head.to_owned()));
            true
        };
        ensure_managed_container(&root, &repository.metadata_directory).map_err(failed)?;
        let container = root.join(MANAGED_WORKTREE_DIRECTORY);
        let destination = naming::numbered(fragment)
            .map(|name| container.join(name))
            .find(|path| std::fs::symlink_metadata(path).is_err())
            .ok_or_else(|| failed("no free name is left for the worktree".to_owned()))?;
        let text = destination
            .to_str()
            .ok_or_else(|| failed("the worktree's path is not text Git can take".to_owned()))?;
        // Noted before it is tried: a hook of the user's may fail what Git
        // added all the same.
        made.worktree = Some((destination.clone(), target.branch.to_owned()));
        self.mutate(
            &root,
            &["worktree", "add", "--quiet", "--", text, target.branch],
        )
        .await
        .map_err(|why| failed(format!("Git could not add the worktree: {why}")))?;
        let registration = self.registration_of(&destination).await.map_err(failed)?;
        mark_managed(&registration).map_err(failed)?;
        Ok((canonical_checkout_path(&destination), on_head, false))
    }

    /// Has the Worktree at `root` await the Session to begin there, where it is
    /// a Managed one.
    async fn await_session_in(&self, root: &Path) -> Result<(), String> {
        mark_awaiting_session(&self.registration_of(root).await?)
    }

    /// The registration of the Worktree at `root`. Asked of Git, since a
    /// Worktree may name its own relative to itself
    /// (`worktree.useRelativePaths`).
    async fn registration_of(&self, root: &Path) -> Result<PathBuf, String> {
        self.text(root, &["rev-parse", "--path-format=absolute", "--git-dir"])
            .await?
            .map(PathBuf::from)
            .ok_or_else(|| "the worktree names no registration".to_owned())
    }

    /// Records on the target's branch the pull request it is for, its base,
    /// and where a push from it goes, answering what its configuration says
    /// after. A branch found here keeps whatever it already tracks, and one
    /// that went its own way is left as it was: it only shares the pull
    /// request's name.
    async fn configure_branch(
        &self,
        directory: &Path,
        plan: &PullRequestCheckoutPlan,
        target: &Target<'_>,
        before: BranchSettings,
        is_on_pr_head: bool,
        made: &mut Made,
    ) -> Result<BranchSettings, String> {
        let is_its = !target.exists || before.is_of(plan);
        if !is_its && !is_on_pr_head {
            return Ok(before);
        }
        let mut wanted = vec![
            (PULL_REQUEST, Some(plan.number.to_string())),
            (PULL_REQUEST_REMOTE, Some(plan.base_remote.clone())),
        ];
        if is_on_pr_head {
            wanted.push((PULL_REQUEST_HEAD, Some(target.head.to_owned())));
        }
        if is_its || before.base_branch.is_none() {
            wanted.push((BASE_BRANCH, Some(plan.base_branch.clone())));
        }
        if !target.exists || (before.remote.is_none() && before.push_remote.is_none()) {
            let merge = format!("refs/heads/{}", plan.head_branch);
            let (remote, push_remote, merge) = match &plan.push {
                PullRequestPush::Remote { remote } => (Some(remote.clone()), None, Some(merge)),
                PullRequestPush::Url { url } => (Some(url.clone()), Some(url.clone()), Some(merge)),
                PullRequestPush::ReadOnly => (None, None, None),
            };
            wanted.extend([(REMOTE, remote), (PUSH_REMOTE, push_remote), (MERGE, merge)]);
        }
        let mut after = before;
        for (name, value) in wanted {
            let held = after.value(name);
            if held == value {
                continue;
            }
            let key = format!("branch.{}.{name}", target.branch);
            match &value {
                Some(value) => self.configure(directory, &key, value).await?,
                None => {
                    self.mutate(directory, &["config", "--local", "--unset", &key])
                        .await?
                }
            }
            // One made here takes its configuration with it as it goes.
            if target.exists {
                made.configured.push((key, held));
            }
            after.set(name, value);
        }
        Ok(after)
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
                .map(|file| format!("{:?}:{}", file.change, file.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(&status.staged),
            ["Modified:staged.rs", "Modified:both.rs", "Renamed:new.rs"]
        );
        assert_eq!(
            paths(&status.unstaged),
            [
                "Modified:changed file.rs",
                "Modified:both.rs",
                "Unmerged:conflict.rs"
            ]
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
        let default = |refs: &[(&str, &str)]| {
            let listed = refs
                .iter()
                .map(|(name, points_to)| format!(" \u{1f}{name}\u{1f}abc\u{1f}\u{1f}{points_to}"))
                .collect::<Vec<_>>();
            default_branch(&listed_refs(&listed.join("\n")))
        };
        let origin = ("refs/remotes/origin/HEAD", "refs/remotes/origin/main");
        for (refs, expected) in [
            (
                vec![
                    ("refs/heads/main", ""),
                    origin,
                    ("refs/remotes/upstream/HEAD", "refs/remotes/upstream/trunk"),
                ],
                Some("upstream/trunk"),
            ),
            (
                vec![("refs/heads/main", ""), ("refs/remotes/origin/master", "")],
                Some("origin/master"),
            ),
            (
                vec![origin, ("refs/remotes/upstream/main", "")],
                Some("upstream/main"),
            ),
            (vec![("refs/heads/main", "")], Some("main")),
            (vec![("refs/heads/dev", "")], None),
        ] {
            assert_eq!(default(&refs).as_deref(), expected, "{refs:?}");
        }
    }

    #[test]
    fn a_base_is_offered_by_how_lately_it_was_committed_to_and_a_bots_after_every_other() {
        let offered = |refs: &[(String, i64)], default: &str| {
            let listed = refs
                .iter()
                .map(|(name, at)| format!(" \u{1f}{name}\u{1f}abc\u{1f}\u{1f}\u{1f}{at}"))
                .collect::<Vec<_>>();
            base_branches(&listed_refs(&listed.join("\n")), Some(default))
        };
        let there = |name: &str, at| (format!("refs/remotes/origin/{name}"), at);
        let mut refs = vec![
            there("dependabot/cargo/serde", 90),
            there("aged", 10),
            there("main", 20),
            there("renovate/tokio", 95),
            there("release/0.9", 40),
            there("next", 40),
            there("renovate-docs", 30),
            ("refs/heads/here-alone".to_owned(), 99),
            ("refs/remotes/fork/main".to_owned(), 99),
        ];
        assert_eq!(
            offered(&refs, "origin/main"),
            [
                "main",
                "next",
                "release/0.9",
                "renovate-docs",
                "aged",
                "renovate/tokio",
                "dependabot/cargo/serde"
            ]
        );
        assert_eq!(offered(&refs, "trunk"), ["trunk", "here-alone"]);
        // Of more than are listed, those left out are the bots' and the oldest.
        refs.extend((0..200).map(|at| there(&format!("dependabot/npm/{at:03}"), 1_000 + at)));
        refs.extend((0..60).map(|at| there(&format!("a{at:02}"), -at)));
        let listed = offered(&refs, "origin/main");
        assert_eq!(listed.len(), BASE_BRANCHES_LISTED);
        assert_eq!(listed[..3], ["main", "next", "release/0.9"]);
        assert!(!listed.iter().any(|name| name.starts_with("dependabot/")));
    }

    #[test]
    fn a_branch_that_only_shares_the_name_is_left_to_whoever_made_it() {
        let plan = |number, same_repository| PullRequestCheckoutPlan {
            number,
            base_remote: "upstream".into(),
            base_branch: "main".into(),
            head_branch: "fix".into(),
            same_repository,
            push: PullRequestPush::ReadOnly,
            place: PullRequestCheckoutPlace::Worktree {
                fragment: "x".into(),
            },
        };
        let checked_out_for = |number, tracking: bool| BranchSettings {
            pull_request: Some(number),
            pull_request_remote: Some("upstream".into()),
            remote: tracking.then(|| "upstream".into()),
            merge: tracking.then(|| "refs/heads/fix".into()),
            ..BranchSettings::default()
        };
        let named = |plan: &PullRequestCheckoutPlan,
                     existing: &[&str],
                     settings: Vec<(&str, BranchSettings)>| {
            local_branch(
                plan,
                &existing
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>(),
                &settings
                    .into_iter()
                    .map(|(name, settings)| (name.to_owned(), settings))
                    .collect(),
            )
            .unwrap()
        };
        let fork = plan(7, false);
        assert_eq!(named(&fork, &["main"], vec![]), "fix");
        assert_eq!(named(&fork, &["fix"], vec![]), "pr/7-fix");
        // Nor beside one that differs in case alone, or needs it a directory.
        assert_eq!(named(&fork, &["Fix"], vec![]), "pr/7-fix");
        assert_eq!(named(&fork, &["fix/old"], vec![]), "pr/7-fix");
        let own = vec![("fix", checked_out_for(7, false))];
        assert_eq!(named(&fork, &["fix"], own), "fix");
        // A name aside may be another remote's pull request of that number.
        let elsewhere = BranchSettings {
            pull_request_remote: Some("origin".into()),
            ..checked_out_for(7, false)
        };
        assert_eq!(
            named(&fork, &["fix", "pr/7-fix"], vec![("pr/7-fix", elsewhere)]),
            "pr/7-fix-2"
        );
        let same = plan(7, true);
        assert_eq!(named(&same, &["fix"], vec![]), "fix");
        // The base repository's own branch, a later pull request's again;
        // and a fork's that took the name first.
        let earlier = vec![("fix", checked_out_for(3, true))];
        assert_eq!(named(&same, &["fix"], earlier), "fix");
        let forks = vec![("fix", checked_out_for(3, false))];
        assert_eq!(named(&same, &["fix"], forks), "pr/7-fix");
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

    /// A Repository with a commit, and a linked Worktree of it on `theirs`.
    async fn with_a_worktree() -> (tempfile::TempDir, PathBuf, PathBuf, GitSourceControl) {
        let temporary = tempfile::tempdir().unwrap();
        let root = crate::paths::canonical(temporary.path()).unwrap();
        let (main, linked) = (root.join("main"), root.join("linked"));
        std::fs::create_dir(&main).unwrap();
        let mut git = GitSourceControl::default();
        for role in ["AUTHOR", "COMMITTER"] {
            git = git
                .with_environment(format!("GIT_{role}_NAME"), "Shaman Test")
                .with_environment(format!("GIT_{role}_EMAIL"), "shaman@example.invalid");
        }
        for args in [
            &["init", "--quiet", "-b", "main"][..],
            &["config", "commit.gpgsign", "false"],
            &["commit", "--quiet", "--allow-empty", "-m", "begin"],
            &["branch", "fix"],
            &["commit", "--quiet", "--allow-empty", "-m", "on"],
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "theirs",
                "../linked",
                "fix",
            ],
        ] {
            git.mutate(&main, args).await.unwrap();
        }
        (temporary, main, linked, git)
    }

    /// Another process may take the very place a checkout was about to.
    #[tokio::test]
    async fn a_worktree_on_another_branch_is_never_taken_for_one_s_own() {
        let (_temporary, main, linked, git) = with_a_worktree().await;
        let made = |branch: &str| Made {
            worktree: Some((linked.clone(), branch.to_owned())),
            ..Made::default()
        };
        git.unmake(&main, made("fix")).await;
        assert!(linked.join(".git").exists(), "somebody else's is left");
        git.unmake(&main, made("theirs")).await;
        assert!(!linked.exists());
        // Nor is a directory beneath the main Worktree that is no Worktree.
        let plain = main.join("plain");
        std::fs::create_dir(&plain).unwrap();
        git.unmake(
            &main,
            Made {
                worktree: Some((plain.clone(), "main".into())),
                ..Made::default()
            },
        )
        .await;
        assert!(plain.exists());
    }

    /// Whoever works in a Worktree may switch it between its being listed
    /// and its being moved.
    #[tokio::test]
    async fn a_worktree_switched_meanwhile_is_not_moved() {
        let (_temporary, main, linked, git) = with_a_worktree().await;
        let head = git.commit_of(&main, "main").await.unwrap().unwrap();
        let before = git.commit_of(&main, "theirs").await.unwrap();
        let target = |branch| Target {
            branch,
            head: &head,
            exists: true,
            published: Vec::new(),
        };
        let moved = git.advance(&main, &target("fix"), Some(&linked)).await;
        assert_eq!(moved, Ok(false));
        assert!(git.stands_on(&linked, "theirs").await);
        assert_eq!(git.commit_of(&main, "theirs").await.unwrap(), before);
        assert_eq!(git.commit_of(&main, "fix").await.unwrap(), before);
        let moved = git.advance(&main, &target("theirs"), Some(&linked)).await;
        assert_eq!(moved, Ok(true));
        assert_eq!(git.commit_of(&main, "theirs").await.unwrap(), Some(head));
    }
}
