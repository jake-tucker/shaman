//! What Git says of a change, for the copy written of one: what a commit of it
//! would hold, what a branch commits that its base does not have, how the
//! Repository's recent commits read, and its pull request template. Each is
//! read up to a bound, and Git stopped there, however much there is.
use super::{
    actions::{LISTING_BYTES, failed, names_of, path_list, refused},
    index,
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
/// How many files too large to be read are named.
const FILES_UNREAD_NAMED: usize = 100;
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
    pub(super) cut: bool,
}

impl Captured {
    /// The fields printed, each ended by a NUL: where it was cut, without the
    /// one it was cut in, which may read as the name of something else.
    pub(super) fn whole_fields(&self) -> &[u8] {
        let end = if self.cut {
            let last = self.bytes.iter().rposition(|byte| *byte == 0);
            last.map_or(0, |at| at + 1)
        } else {
            self.bytes.len()
        };
        &self.bytes[..end]
    }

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

/// The most files of a change that are read, the largest of them, and how much
/// they may come to: past any of them a file is named and not read.
const FILES_READ: usize = 2_000;
const FILE_BYTES: u64 = 1024 * 1024;
const TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// The files whose contents are no one's to send anywhere, by what they are
/// called: each is named in what is read of a change, and no more.
const KEPT_TO_THEMSELVES: [&str; 15] = [
    ".env*",
    "*.env",
    "*.pem",
    "*.key",
    "*.p8",
    "*.p12",
    "*.pfx",
    "*.jks",
    "*.keystore",
    "*.ppk",
    "*.tfvars",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
];

/// What SSH calls the private keys it makes, each of which may be followed by
/// more, as in `id_rsa.bak` and `id_ed25519_old`: `id_ecdsa_sk` is one of
/// `id_ecdsa`, and `id_map.rs` is none.
const PRIVATE_KEYS: [&str; 5] = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "id_xmss"];

/// The files called as those kept to themselves are that are there to be
/// read, beside the public half of each private key.
const THERE_TO_BE_READ: [&str; 3] = [".env.example", ".env.sample", ".env.template"];

/// What the files kept to themselves are called, as Git matches names.
fn kept_names() -> impl Iterator<Item = String> {
    let keys = PRIVATE_KEYS
        .iter()
        .flat_map(|key| [(*key).to_owned(), format!("{key}[._-]*")]);
    KEPT_TO_THEMSELVES
        .iter()
        .map(|name| (*name).to_owned())
        .chain(keys)
}

/// What those of them are called that need not be.
fn open_names() -> impl Iterator<Item = String> {
    let public_halves = PRIVATE_KEYS
        .iter()
        .flat_map(|key| [format!("{key}.pub"), format!("{key}[._-]*.pub")]);
    THERE_TO_BE_READ
        .iter()
        .map(|name| (*name).to_owned())
        .chain(public_halves)
}

/// The pathspecs leaving out the files kept to themselves, wherever they are
/// and whatever their case.
fn leaving_out_secrets() -> Vec<String> {
    kept_names()
        .map(|name| format!(":(exclude,icase,glob)**/{name}"))
        .collect()
}

/// The pathspecs of what [`leaving_out_secrets`] leaves out and need not have:
/// a pathspec that leaves out has no exceptions, so these are read after.
fn let_through() -> Vec<String> {
    open_names()
        .map(|name| format!(":(icase,glob)**/{name}"))
        .collect()
}

/// Whether the file at `path` is kept to itself, by its name.
fn is_kept_to_itself(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let is = |pattern: String| names(pattern.as_bytes(), name.as_bytes());
    kept_names().any(is) && !open_names().any(is)
}

/// Whether `pattern` names `name`, as Git reads the patterns here: `*` stands
/// for anything, and characters in brackets for any one of them.
fn names(pattern: &[u8], name: &[u8]) -> bool {
    match pattern {
        [] => name.is_empty(),
        [b'*', rest @ ..] => (0..=name.len()).any(|at| names(rest, &name[at..])),
        [b'[', rest @ ..] => {
            let mut parts = rest.splitn(2, |byte| *byte == b']');
            let any = parts.next().unwrap_or_default();
            let rest = parts.next().unwrap_or_default();
            name.split_first()
                .is_some_and(|(first, after)| any.contains(first) && names(rest, after))
        }
        [byte, rest @ ..] => name
            .split_first()
            .is_some_and(|(first, after)| first == byte && names(rest, after)),
    }
}

/// The most files renamed from one kept to itself that are left out by name.
const RENAMED_LEFT_OUT: usize = 64;

/// What a file kept to itself is called now, through every rename `renames`
/// lists as Git does: how alike, from what, to what.
fn renamed_secrets(renames: &[u8]) -> std::collections::BTreeSet<String> {
    let fields = names_of(renames);
    let renames = fields
        .as_chunks()
        .0
        .iter()
        .map(|[_, from, to]| {
            let name = |name: &[u8]| String::from_utf8_lossy(name).into_owned();
            (name(from), name(to))
        })
        .collect::<Vec<_>>();
    let mut secret = std::collections::BTreeSet::new();
    loop {
        let held = secret.len();
        for (from, to) in &renames {
            if is_kept_to_itself(from) || secret.contains(from) {
                secret.insert(to.clone());
            }
        }
        if secret.len() == held {
            return secret;
        }
    }
}

/// A Worktree's changes staged in a place of their own, objects and all, so
/// that reading them writes nothing to the Repository.
struct ReadApart {
    _directory: tempfile::TempDir,
    index: PathBuf,
    objects: PathBuf,
    /// The Repository's own objects, as Git reads a list of such places.
    alternates: String,
    /// The files changed that are too large, or too many, to be read.
    unread: Vec<WorkingTreeFile>,
}

impl ReadApart {
    fn environment(&self) -> [(&str, &OsStr); 3] {
        [
            ("GIT_INDEX_FILE", self.index.as_os_str()),
            ("GIT_OBJECT_DIRECTORY", self.objects.as_os_str()),
            (
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                OsStr::new(&self.alternates),
            ),
        ]
    }
}

/// `path` as Git reads one of a list of places: quoted, since it may hold the
/// very character that parts them.
fn one_of_a_list(path: &str) -> String {
    format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `ls-files -t -z` read: each file changed, how, and under its own name.
fn parse_changed(bytes: &[u8]) -> Vec<(Vec<u8>, WorkingTreeChange)> {
    let mut changed: std::collections::BTreeMap<Vec<u8>, WorkingTreeChange> = Default::default();
    for entry in names_of(bytes) {
        let (Some(tag), Some(name)) = (entry.first(), entry.get(2..)) else {
            continue;
        };
        let change = match tag {
            b'?' => WorkingTreeChange::Added,
            b'R' => WorkingTreeChange::Deleted,
            _ => WorkingTreeChange::Modified,
        };
        // One removed is listed as changed as well.
        let held = changed.entry(name.to_vec()).or_insert(change);
        if change == WorkingTreeChange::Deleted {
            *held = change;
        }
    }
    changed.into_iter().collect()
}

/// Whether `file` is one of `paths`, or lies in a directory that is.
fn is_among(file: &[u8], paths: &[String]) -> bool {
    paths.iter().any(|path| {
        let path = path.strip_prefix("./").unwrap_or(path);
        let path = path.trim_end_matches('/').as_bytes();
        file.strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
    })
}

/// Which of `changed`, at `root`, are read, and which are only named.
fn within_bounds(
    root: &Path,
    changed: Vec<(Vec<u8>, WorkingTreeChange)>,
) -> (Vec<Vec<u8>>, Vec<WorkingTreeFile>) {
    let mut left = TOTAL_BYTES;
    let mut read = Vec::new();
    let mut unread = Vec::new();
    for (name, change) in changed {
        let path = String::from_utf8_lossy(&name).into_owned();
        let size = match change {
            WorkingTreeChange::Deleted => 0,
            _ => std::fs::symlink_metadata(root.join(&path)).map_or(0, |file| file.len()),
        };
        if size > FILE_BYTES || size > left || read.len() >= FILES_READ {
            unread.push(WorkingTreeFile { path, change });
        } else {
            left -= size;
            read.push(name);
        }
    }
    (read, unread)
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
                return Err(self.told(directory, args, &said).await.trim().to_owned());
            }
            bytes.truncate(most);
            Ok(Captured { bytes, cut })
        };
        tokio::time::timeout(self.mutation_timeout, reading)
            .await
            .map_err(|_| "Git operation timed out".to_owned())?
    }

    /// Everything changed at `root`, or `paths` alone, staged apart from the
    /// Repository.
    async fn read_apart(
        &self,
        root: &Path,
        paths: Option<&[String]>,
        born: bool,
    ) -> Result<ReadApart, String> {
        let unmade = |error: std::io::Error| format!("the changes could not be read: {error}");
        let directory = tempfile::Builder::new()
            .prefix("shaman-changes-")
            .tempdir()
            .map_err(unmade)?;
        let objects = directory.path().join("objects");
        tokio::fs::create_dir(&objects).await.map_err(unmade)?;
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ];
        let own = self
            .text(root, &args)
            .await?
            .ok_or("Git did not say where it keeps its objects")?;
        let copied = self.copied_index(root, directory.path()).await?;
        if paths.is_some() {
            self.empty_index(root, &copied, born).await?;
        }
        let mut apart = ReadApart {
            _directory: directory,
            index: copied,
            objects,
            alternates: one_of_a_list(&own),
            unread: Vec::new(),
        };
        let args = [
            "ls-files",
            "-t",
            "-z",
            "--others",
            "--modified",
            "--deleted",
            "--exclude-standard",
        ];
        let listed = self
            .captured(root, &args, None, &apart.environment(), self.listing_bytes)
            .await?;
        let mut changed = parse_changed(listed.whole_fields());
        if let Some(paths) = paths {
            changed.retain(|(file, _)| is_among(file, paths));
        }
        let at = root.to_owned();
        let (read, unread) = tokio::task::spawn_blocking(move || within_bounds(&at, changed))
            .await
            .map_err(|error| error.to_string())?;
        apart.unread = unread;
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
        let list = path_list(read.iter().map(Vec::as_slice));
        self.captured(
            root,
            &args,
            Some(&list),
            &apart.environment(),
            LISTING_BYTES,
        )
        .await?;
        Ok(apart)
    }

    pub(super) async fn changes_read_apart(
        &self,
        root: &Path,
        paths: Option<&[String]>,
        budget: ChangeBudget,
    ) -> Result<CommitChanges, GitActionError> {
        let head = self.commit_of(root, "HEAD").await.map_err(failed)?;
        let apart = self
            .read_apart(root, paths, head.is_some())
            .await
            .map_err(failed)?;
        let against = match head {
            Some(head) => head,
            None => self.empty_tree(root).await.map_err(failed)?,
        };
        let staged = ["--cached", &against, "--"];
        let environment = apart.environment();
        let names = ["--name-status", "-z"];
        let listed = self
            .diff(root, &names, &staged, &environment, self.listing_bytes)
            .await?;
        let mut files = parse_name_status(listed.whole_fields());
        files.extend(apart.unread.iter().cloned());
        let summary = self.summary(root, &staged, &environment, budget).await?;
        let unread = apart
            .unread
            .iter()
            .take(FILES_UNREAD_NAMED)
            .map(|file| format!(" {} | too large to read\n", file.path))
            .collect::<String>();
        Ok(CommitChanges {
            files,
            summary: summary + &unread,
            patch: self
                .patch(root, &staged, None, &environment, budget)
                .await?,
        })
    }

    /// How much of each file changes `between` two states.
    async fn summary(
        &self,
        root: &Path,
        between: &[&str],
        environment: &[(&str, &OsStr)],
        budget: ChangeBudget,
    ) -> Result<String, GitActionError> {
        self.diff(root, &["--stat=120"], between, environment, budget.summary)
            .await
            .map(Captured::text)
    }

    /// The pathspecs leaving out whatever a file kept to itself was renamed to
    /// `between` two states, or by any commit after `since`; none where they
    /// cannot all be named.
    async fn leaving_out_renamed(
        &self,
        root: &Path,
        between: &[&str],
        since: Option<&str>,
        environment: &[(&str, &OsStr)],
    ) -> Result<Option<Vec<String>>, GitActionError> {
        let form = ["--name-status", "-z", "--diff-filter=R"];
        let listed = self
            .diff(root, &form, between, environment, self.listing_bytes)
            .await?;
        let mut whole = !listed.cut;
        let mut renames = listed.whole_fields().to_vec();
        if let Some(since) = since {
            // One made and then renamed there reads, from end to end, as made
            // under its last name.
            let commits = format!("{since}..HEAD");
            let mut args = vec![
                "log",
                "--no-color",
                "--no-show-signature",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                "--format=",
            ];
            args.extend(form);
            args.extend([commits.as_str(), "--"]);
            let listed = self
                .captured(root, &args, None, environment, self.listing_bytes)
                .await
                .map_err(failed)?;
            whole &= !listed.cut;
            renames.extend(listed.whole_fields());
        }
        let secret = renamed_secrets(&renames);
        let named = whole
            && secret.len() <= RENAMED_LEFT_OUT
            && !secret
                .iter()
                .any(|name| name.contains(char::REPLACEMENT_CHARACTER));
        Ok(named.then(|| {
            secret
                .into_iter()
                .map(|name| format!(":(exclude,literal){name}"))
                .collect()
        }))
    }

    /// What changes `between` two states, but for what is in a file kept to
    /// itself, by its name now or any it had, the commits after `since` among
    /// those it may have had it in.
    async fn patch(
        &self,
        root: &Path,
        between: &[&str],
        since: Option<&str>,
        environment: &[(&str, &OsStr)],
        budget: ChangeBudget,
    ) -> Result<String, GitActionError> {
        let Some(renamed) = self
            .leaving_out_renamed(root, between, since, environment)
            .await?
        else {
            return Ok("[not shown: files that may hold secrets were renamed]\n".to_owned());
        };
        let among = |mut paths: Vec<String>, most: usize| {
            paths.extend(renamed.iter().cloned());
            async move {
                let between = between
                    .iter()
                    .copied()
                    .chain(paths.iter().map(String::as_str))
                    .collect::<Vec<_>>();
                self.diff(root, &["--patch"], &between, environment, most)
                    .await
            }
        };
        let mut read = among(leaving_out_secrets(), budget.patch).await?;
        if !read.cut {
            let left = budget.patch.saturating_sub(read.bytes.len());
            let more = among(let_through(), left).await?;
            read.bytes.extend(more.bytes);
            read.cut = more.cut;
        }
        Ok(read.text())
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
        let args = ["hash-object", "-t", "tree", "--stdin"];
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
            files: Vec::new(),
            summary: self.summary(root, &committed, &[], budget).await?,
            patch: self
                .patch(root, &committed, Some(fork.trim()), &[], budget)
                .await?,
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
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || template_in(&root))
            .await
            .ok()
            .flatten()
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
    fn a_secret_file_is_known_by_its_name_as_git_knows_it() {
        for kept in [
            ".env",
            "a/.ENV.local",
            "x.env",
            "id_rsa",
            "k/id_rsa_old",
            "id_ecdsa_sk",
        ] {
            assert!(is_kept_to_itself(kept), "{kept}");
        }
        for open in [
            ".env.example",
            "id_rsa.pub",
            "id_rsa-old.pub",
            "id_map.rs",
            "id_rsapi.rs",
        ] {
            assert!(!is_kept_to_itself(open), "{open}");
        }
    }

    #[test]
    fn a_field_a_listing_was_cut_in_is_none_of_it() {
        let cut = |bytes: &[u8], cut| Captured {
            bytes: bytes.to_vec(),
            cut,
        };
        assert_eq!(cut(b"a\0lib/b\0lib", true).whole_fields(), b"a\0lib/b\0");
        assert_eq!(cut(b"lib", true).whole_fields(), b"");
        assert_eq!(cut(b"a\0b\0", false).whole_fields(), b"a\0b\0");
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
