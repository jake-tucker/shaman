//! What Git says of a change, for the copy written of one: what a commit of it
//! would hold, what a branch commits that its base does not have, how the
//! Repository's recent commits read, and its pull request template. Each is
//! read up to a bound, and Git stopped there, however much there is.
use super::{
    actions::{LISTING_BYTES, failed, names_of, refused},
    pull_requests::change_of,
    *,
};
use crate::{
    process_tree::{Descendants, ProcessTree},
    source_control::{BranchChanges, ChangeBudget, CommitChanges, PullRequestTemplate},
};
use std::ffi::OsStr;

/// Where a Repository keeps its pull request template, the first that is
/// there taken.
const TEMPLATES: [&str; 4] = [
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/pull_request_template.md",
    "docs/pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
];
/// The most of a pull request template that is read.
const TEMPLATE_BYTES: usize = 16 * 1024;
/// The most of a log of subjects that is read.
const SUBJECTS_BYTES: usize = 16 * 1024;
/// The most commits of a branch that are read to write of it.
const COMMITS_READ: usize = 100;
/// How a diff is asked for, so that nothing a Repository configures runs.
const DIFF: [&str; 5] = [
    "diff",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--find-renames",
];

/// What a Git command printed, up to what was asked for of it.
pub(super) struct Captured {
    pub(super) bytes: Vec<u8>,
    /// Whether it had more to print.
    cut: bool,
}

impl Captured {
    /// As text: whole lines alone where it was cut, and saying it was.
    fn text(self) -> String {
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.cut {
            text.truncate(text.rfind('\n').map_or(0, |at| at + 1));
            text.push_str("[cut short]\n");
        }
        text
    }
}

/// `--name-status -z` read: each file changed, a renamed one by its new path.
fn parse_name_status(bytes: &[u8]) -> Vec<WorkingTreeFile> {
    let mut fields = bytes
        .split(|byte| *byte == 0)
        .map(|field| String::from_utf8_lossy(field).into_owned());
    let mut files = Vec::new();
    while let Some(status) = fields.next() {
        let Some(change) = status.chars().next().and_then(change_of) else {
            continue;
        };
        let Some(mut path) = fields.next() else { break };
        if matches!(
            change,
            WorkingTreeChange::Renamed | WorkingTreeChange::Copied
        ) {
            let Some(to) = fields.next() else { break };
            path = to;
        }
        files.push(WorkingTreeFile { path, change });
    }
    files
}

/// The template `bytes` hold, kept at `path`, unless it says nothing.
fn template(path: &str, bytes: &[u8]) -> Option<PullRequestTemplate> {
    let text =
        String::from_utf8_lossy(&bytes[..bytes.len().min(TEMPLATE_BYTES)]).replace("\r\n", "\n");
    (!text.trim().is_empty()).then(|| PullRequestTemplate {
        path: path.to_owned(),
        text,
    })
}

/// The template the Worktree at `root` has. One that is a link is read only
/// where it leads to a file within the Worktree.
fn template_in(root: &Path) -> Option<PullRequestTemplate> {
    use std::io::Read as _;
    let root = crate::paths::canonical(root).ok()?;
    TEMPLATES.into_iter().find_map(|path| {
        let file = crate::paths::canonical(root.join(path)).ok()?;
        if !file.starts_with(&root) || !file.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(file)
            .ok()?
            .take(TEMPLATE_BYTES as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        template(path, &bytes)
    })
}

impl GitSourceControl {
    /// What `args` printed, up to `most` bytes of it, where Git is stopped, or
    /// what Git said refusing them.
    pub(super) async fn captured(
        &self,
        directory: &Path,
        args: &[&str],
        input: Option<&[u8]>,
        environment: &[(&str, &OsStr)],
        most: usize,
    ) -> Result<Captured, String> {
        use tokio::io::AsyncReadExt as _;
        let unrun = |error: std::io::Error| format!("Git could not run: {error}");
        let mut command = self
            .git_command(directory, args, input)
            .await
            .map_err(String::from)?;
        command
            .envs(environment.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let reading = async {
            let (tree, pipes) = ProcessTree::spawn(&mut command, Descendants::MayOutliveRoot)
                .await
                .map_err(unrun)?;
            let (Some(mut stdout), Some(mut stderr)) = (pipes.stdout, pipes.stderr) else {
                return Err("Git gave no output to read".to_owned());
            };
            let mut bytes = Vec::new();
            let mut said = Vec::new();
            let cut = {
                let printed = async {
                    (&mut stdout)
                        .take(most as u64 + 1)
                        .read_to_end(&mut bytes)
                        .await
                };
                let heard = stderr.read_to_end(&mut said);
                tokio::pin!(printed, heard);
                let mut hearing = true;
                let read = loop {
                    tokio::select! {
                        read = &mut printed => break read.map_err(unrun)?,
                        heard = &mut heard, if hearing => {
                            heard.map_err(unrun)?;
                            hearing = false;
                        }
                    }
                };
                if read > most {
                    let _ = tree.terminate();
                } else if hearing {
                    heard.await.map_err(unrun)?;
                }
                read > most
            };
            let status = tree.wait().await.map_err(unrun)?;
            if !cut && !status.success() {
                return Err(String::from_utf8_lossy(&said).trim().to_owned());
            }
            bytes.truncate(most);
            Ok(Captured { bytes, cut })
        };
        tokio::time::timeout(self.mutation_timeout, reading)
            .await
            .map_err(|_| "Git operation timed out".to_owned())?
    }

    pub(super) async fn changes_to_commit_in(
        &self,
        root: &Path,
        paths: Option<&[String]>,
        budget: ChangeBudget,
    ) -> Result<CommitChanges, GitActionError> {
        let head = self.commit_of(root, "HEAD").await.map_err(failed)?;
        let apart = self
            .apart_index(root, head.is_some())
            .await
            .map_err(failed)?;
        self.stage(root, Some(&apart.index), paths).await?;
        let against = match head {
            Some(head) => head,
            None => self.empty_tree(root).await.map_err(failed)?,
        };
        let staged = ["--cached", &against, "--"];
        let environment = [("GIT_INDEX_FILE", apart.index.as_os_str())];
        let files = self
            .diff(
                root,
                &["--name-status", "-z"],
                &staged,
                &environment,
                LISTING_BYTES,
            )
            .await?;
        Ok(CommitChanges {
            files: parse_name_status(&files.bytes),
            summary: self
                .diff(root, &["--stat=120"], &staged, &environment, budget.summary)
                .await?
                .text(),
            patch: self
                .diff(root, &["--patch"], &staged, &environment, budget.patch)
                .await?
                .text(),
        })
    }

    async fn diff(
        &self,
        root: &Path,
        form: &[&str],
        between: &[&str],
        environment: &[(&str, &OsStr)],
        most: usize,
    ) -> Result<Captured, GitActionError> {
        let args = [&DIFF, form, between].concat();
        self.captured(root, &args, None, environment, most)
            .await
            .map_err(failed)
    }

    /// The tree with nothing in it, by the name this Repository's hash gives
    /// it, which a first commit is told against.
    async fn empty_tree(&self, root: &Path) -> Result<String, String> {
        let args = ["hash-object", "-t", "tree", "-w", "--stdin"];
        let named = self.captured(root, &args, Some(b""), &[], 128).await?;
        Ok(named.text().trim().to_owned())
    }

    /// The commit the branch `base` names stands at: as the Repository's
    /// `upstream` or `origin` last had it, or else here.
    async fn base_tip(&self, root: &Path, base: &str) -> Result<String, GitActionError> {
        for reference in [
            format!("refs/remotes/upstream/{base}"),
            format!("refs/remotes/origin/{base}"),
            format!("refs/heads/{base}"),
            format!("refs/remotes/{base}"),
        ] {
            if let Some(commit) = self.commit_of(root, &reference).await.map_err(failed)? {
                return Ok(commit);
            }
        }
        Err(refused(
            GitActionErrorKind::InvalidRequest,
            format!("no branch here is called {base}"),
        ))
    }

    pub(super) async fn branch_changes_since(
        &self,
        root: &Path,
        base: &str,
        budget: ChangeBudget,
    ) -> Result<BranchChanges, GitActionError> {
        let base = self.base_tip(root, base).await?;
        let mut commits = self
            .commits_since(root, &base, COMMITS_READ)
            .await
            .map_err(failed)?;
        let mut left = budget.log;
        commits.retain_mut(|commit| {
            // No one commit's words crowd out every other's.
            let most = commit.body.floor_char_boundary(left / 4);
            commit.body.truncate(most);
            let takes = commit.subject.len() + commit.body.len() + 2;
            let kept = takes <= left;
            left = left.saturating_sub(takes);
            kept
        });
        let args = ["merge-base", "--end-of-options", &base, "HEAD"];
        let fork = self
            .captured(root, &args, None, &[], 128)
            .await
            .map_err(|_| {
                refused(
                    GitActionErrorKind::InvalidRequest,
                    "the branch and the one it would merge into share no commit",
                )
            })?
            .text();
        let committed = [fork.trim(), "HEAD", "--"];
        Ok(BranchChanges {
            commits,
            summary: self
                .diff(root, &["--stat=120"], &committed, &[], budget.summary)
                .await?
                .text(),
            patch: self
                .diff(root, &["--patch"], &committed, &[], budget.patch)
                .await?
                .text(),
        })
    }

    pub(super) async fn recent_subjects_of(
        &self,
        root: &Path,
        most: usize,
    ) -> Result<Vec<String>, String> {
        if self.commit_of(root, "HEAD").await?.is_none() {
            return Ok(Vec::new());
        }
        let count = format!("--max-count={most}");
        let args = [
            "log",
            "--no-color",
            "--no-show-signature",
            &count,
            "--format=%s",
        ];
        let log = self
            .captured(root, &args, None, &[], SUBJECTS_BYTES)
            .await?;
        Ok(String::from_utf8_lossy(&log.bytes)
            .lines()
            .map(str::trim)
            .filter(|subject| !subject.is_empty())
            .map(str::to_owned)
            .collect())
    }

    pub(super) async fn template_for(
        &self,
        root: &Path,
        base: Option<&str>,
    ) -> Option<PullRequestTemplate> {
        if let Some(base) = base
            && let Ok(commit) = self.base_tip(root, base).await
            && let Some(template) = self.template_at(root, &commit).await
        {
            return Some(template);
        }
        template_in(root)
    }

    /// The template `commit` has: a file's own contents, never a link's.
    async fn template_at(&self, root: &Path, commit: &str) -> Option<PullRequestTemplate> {
        let mut args = vec!["ls-tree", "-z", "--full-tree", commit, "--"];
        args.extend(TEMPLATES);
        let listed = self
            .captured(root, &args, None, &[], LISTING_BYTES)
            .await
            .ok()?;
        // `<mode> <type> <object>\t<path>`
        let files = names_of(&listed.bytes)
            .into_iter()
            .filter_map(|entry| {
                let entry = String::from_utf8(entry).ok()?;
                let (facts, path) = entry.split_once('\t')?;
                let mut facts = facts.split(' ');
                let plain = matches!(facts.next()?, "100644" | "100755");
                let blob = facts.nth(1)?.to_owned();
                plain.then(|| (path.to_owned(), blob))
            })
            .collect::<HashMap<_, _>>();
        let (path, blob) = TEMPLATES
            .into_iter()
            .find_map(|path| files.get(path).map(|blob| (path, blob)))?;
        let args = ["cat-file", "blob", blob];
        let kept = self
            .captured(root, &args, None, &[], TEMPLATE_BYTES)
            .await
            .ok()?;
        template(path, &kept.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_status_listing_names_each_file_by_its_new_path() {
        let files = parse_name_status(b"M\0a.rs\0R100\0old.rs\0new name.rs\0D\0gone.rs\0A\0b\0");
        assert_eq!(
            files
                .iter()
                .map(|file| (file.path.as_str(), file.change))
                .collect::<Vec<_>>(),
            [
                ("a.rs", WorkingTreeChange::Modified),
                ("new name.rs", WorkingTreeChange::Renamed),
                ("gone.rs", WorkingTreeChange::Deleted),
                ("b", WorkingTreeChange::Added),
            ]
        );
    }

    #[test]
    fn what_is_cut_short_ends_on_a_whole_line_and_says_so() {
        let captured = Captured {
            bytes: b"one\ntwo\nthr".to_vec(),
            cut: true,
        };
        assert_eq!(captured.text(), "one\ntwo\n[cut short]\n");
    }
}
