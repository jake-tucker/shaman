//! Git's on-disk metadata, read without spawning Git, for the readings
//! checkout observation repeats on every poll, discovery repeats for every
//! Worktree a Repository lists, and a Directory Browser listing repeats for
//! every directory it lists. Each reading either answers as
//! Git would or declines with `None`, and a declined reading is taken by
//! running Git instead: anything this does not fully understand — refs kept
//! in a reftable, a branch that is itself symbolic, an include in the
//! configuration, a file Git would refuse as malformed — costs a spawn rather
//! than a wrong answer. What is not there to be read is no such thing: a
//! Session keeps its checkout after the Worktree is removed, so a root or a
//! Repository that is gone — or a root that was renamed in case alone, replaced
//! by a symlink or another Repository, or left with a broken `.git` file — is
//! asked after on every poll, and is told from disk by
//! [`OnDisk::no_worktree_root`], [`OnDisk::not_checkout_root`], and
//! [`directory_gone`] rather than by a Git that could not run or would only
//! refuse it. A listing alone spawns nothing, since it
//! would cost a spawn per row, and reads only what [`listed_source_control`]
//! names: a revision it cannot read there goes to the Client as unavailable,
//! and a bare Repository is told by its shape and what its configuration says
//! of itself, so that neither refs kept in a reftable nor an include in the
//! configuration keeps it from being marked bare.
//!
//! Two differences are deliberate. Git confirms that the object a branch
//! names exists and peels it to a commit; this takes the object id as the
//! commit without opening the object database. Git refuses to point a branch
//! at anything but a commit, so the two differ only in a corrupted Repository.
//! And configuration is read only as far as it says how to read the
//! Repository: the Repository's own files are parsed whole and their
//! repository format and extensions checked, but user and system
//! configuration is not read, and a value given for any other setting is
//! not judged — though Git refuses to run at all where either is malformed,
//! as for `core.ignoreCase = maybe`.
//!
//! Git replaces a ref, `packed-refs`, and `HEAD` by renaming a finished file
//! into place, so no read here sees one half-written.
use super::{Entry, path_from_bytes};
use crate::protocol::{CheckoutRevision, DirectorySourceControl, RepositoryId};
use std::{
    collections::HashMap,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

/// Maximum number of Repositories whose parsed `packed-refs` tables stay
/// cached in memory at once.
const MAX_PACKED_REFS_CACHES: usize = 128;

#[derive(Default)]
pub(super) struct OnDisk {
    /// Each Repository's packed branches, kept while its `packed-refs` is
    /// unchanged: a large one would otherwise be read whole on every poll.
    packed: Mutex<PackedCache>,
}
#[derive(Default)]
struct PackedCache {
    entries: HashMap<PathBuf, Packed>,
    next_use: u64,
}
impl PackedCache {
    fn get(
        &mut self,
        common: &Path,
        stamp: Stamp,
        id_length: usize,
    ) -> Option<Arc<HashMap<String, String>>> {
        let packed = self.entries.get_mut(common)?;
        if packed.stamp == stamp && packed.id_length == id_length {
            self.next_use += 1;
            packed.last_used = self.next_use;
            return Some(packed.branches.clone());
        }
        None
    }

    fn remove(&mut self, common: &Path) {
        self.entries.remove(common);
    }

    fn insert(
        &mut self,
        common: PathBuf,
        stamp: Stamp,
        id_length: usize,
        branches: Arc<HashMap<String, String>>,
    ) {
        if !self.entries.contains_key(&common)
            && self.entries.len() >= MAX_PACKED_REFS_CACHES
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(path, _)| path.clone())
        {
            self.entries.remove(&oldest);
        }
        self.next_use += 1;
        self.entries.insert(
            common,
            Packed {
                stamp,
                id_length,
                branches,
                last_used: self.next_use,
            },
        );
    }
}
struct Packed {
    stamp: Stamp,
    /// The hash width the file was read at: a Repository whose format
    /// changes must not be answered from ids read at the old width.
    id_length: usize,
    branches: Arc<HashMap<String, String>>,
    last_used: u64,
}
/// What tells a rewritten `packed-refs` from the one last read, as Git's own
/// cache of it tells them: its size, modification time, and on Unix the
/// file itself, which a rename into place always replaces, and its change
/// time, which no rewrite can set back.
#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}
impl Stamp {
    fn of(metadata: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

/// What reading a repository's own `config` on disk learned of its `origin`
/// URL.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum OriginUrl {
    /// `[remote "origin"]` names this URL (trimmed, with credentials redacted).
    Found(String),
    /// The file is plain and names no `origin` remote.
    Absent,
    /// The file cannot be decided on disk (includes, `url.*.insteadOf`
    /// rewrites, per-worktree config, or syntax declined here) — ask Git.
    Declined,
}

impl OnDisk {
    /// The branch and commit a Worktree root's HEAD names, as `symbolic-ref
    /// HEAD` and `rev-parse HEAD^{commit}` would read them.
    pub(super) fn revision(&self, root: &Path) -> Option<CheckoutRevision> {
        let metadata = metadata_directory(root)?;
        let common = common_directory(&metadata)?;
        let format = Format::of(&common, &metadata)?;
        let head = regular_file(&metadata.join("HEAD"))??;
        let head = trim_end(&head);
        let Some(target) = head.strip_prefix(b"ref:") else {
            return Some(CheckoutRevision::Detached {
                commit: format.object_id(head)?,
            });
        };
        let name = std::str::from_utf8(trim_start(target)).ok()?;
        let branch = name.strip_prefix("refs/heads/")?;
        if !valid_ref_name(name) {
            return None;
        }
        let commit = match loose_ref(&common, name, &format)? {
            Some(commit) => Some(commit),
            None => self.packed_branches(&common, &format)?.get(name).cloned(),
        };
        Some(CheckoutRevision::Branch {
            name: branch.to_owned(),
            commit,
        })
    }

    /// The Worktrees `git worktree list` names for the Repository whose
    /// shared metadata is `common`: its main Worktree first, then each linked
    /// one by path. They are named only; observation reads their revisions.
    pub(super) fn worktrees(&self, common: &Path) -> Option<Vec<Entry>> {
        let format = Format::of(common, common)?;
        recognized_head(common, &format)?;
        // Git reads each Worktree's HEAD for its listing, and fails it on
        // packed refs it would refuse.
        self.packed_branches(common, &format)?;
        // Git names the main Worktree for the metadata directory itself, as
        // its parent where that directory is a `.git`.
        let main = if common.file_name().is_some_and(|name| name == ".git") {
            common.parent()?.to_owned()
        } else {
            common.to_owned()
        };
        let mut linked = Vec::new();
        match std::fs::read_dir(common.join("worktrees")) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
            Ok(directory) => {
                for entry in directory {
                    let metadata = entry.ok()?.path();
                    if !metadata.is_dir() {
                        continue;
                    }
                    // Git passes over a Worktree whose pointer back to its
                    // root is missing or empty, but fails the whole listing
                    // on a lock it cannot read.
                    regular_file(&metadata.join("locked"))?;
                    let Some(pointer) = regular_file(&metadata.join("gitdir"))? else {
                        continue;
                    };
                    if pointer.is_empty() {
                        continue;
                    }
                    // One of nothing but space Git reads in a way of its own.
                    let pointer = trim_end(&pointer);
                    if pointer.is_empty() {
                        return None;
                    }
                    let root = pointer_path(pointer.strip_suffix(b"/.git").unwrap_or(pointer))?;
                    linked.push(Entry {
                        root: if root.is_absolute() {
                            root
                        } else {
                            metadata.join(root)
                        },
                        bare: false,
                        revision: None,
                    });
                }
            }
        }
        linked.sort_by(|left, right| left.root.cmp(&right.root));
        let mut entries = vec![Entry {
            root: main,
            // Left unsaid, Git decides bareness from where it runs.
            bare: format.bare?,
            revision: None,
        }];
        entries.extend(linked);
        Some(entries)
    }

    /// Whether `rev-parse --is-bare-repository` run at `common`, a
    /// Repository's shared metadata, would deny it is bare because the
    /// Repository's own configuration says it is not. Discovery reads Git
    /// failing to answer there as a denial too, so only configuration that
    /// calls the Repository bare, or leaves it unsaid, is Git's to judge.
    pub(super) fn configured_not_bare(&self, common: &Path) -> bool {
        Format::of(common, common).is_some_and(|format| format.bare == Some(false))
    }

    /// The `origin` URL as the repository's own `config` gives it, or
    /// [`OriginUrl::Declined`] where Git must judge (an include, a
    /// `url.*.insteadOf` section, per-worktree config, or anything this parser
    /// declines).
    pub(super) fn origin_url(&self, common: &Path) -> OriginUrl {
        let Some(Some(bytes)) = regular_file(&common.join("config")) else {
            return OriginUrl::Declined;
        };
        let mut config = Config::default();
        if config.read(&bytes).is_none() {
            return OriginUrl::Declined;
        }
        if config.url_rewrites
            || (config.worktree_config
                && !matches!(regular_file(&common.join("config.worktree")), Some(None)))
        {
            return OriginUrl::Declined;
        }
        match config
            .origin_url
            .as_deref()
            .and_then(crate::source_control::redacted_repository_url)
        {
            Some(url) => OriginUrl::Found(url),
            None => OriginUrl::Absent,
        }
    }

    /// The root `rev-parse --show-toplevel` would answer at `path`, where
    /// `--git-common-dir` there would answer `common`: Git finds `path`'s own
    /// `.git` first, recognizes the metadata it leads to as sharing `common`,
    /// and takes `path` for that metadata's work tree. Only a root Git would
    /// accept outright is confirmed; one whose ownership only
    /// `safe.directory` could vouch for, or anything else less plain, is left
    /// to Git to judge.
    ///
    /// Git run there would refuse configuration it cannot accept, which is
    /// judged here only as far as the Git that discovered the Repository
    /// already ran on it: the shared, user and system configuration, but not
    /// what a Worktree has of its own, which only Git run in that Worktree
    /// reads. A Worktree with any is left to Git. What user or system
    /// configuration includes for some Worktrees alone, by their branch or
    /// metadata, is not read here at all.
    pub(super) fn worktree_root(&self, path: &Path, common: &Path) -> Option<PathBuf> {
        let root = crate::paths::canonical(path).ok()?;
        let metadata = crate::paths::canonical(metadata_directory(&root)?).ok()?;
        if crate::paths::canonical(common_directory(&metadata)?).ok()? != common {
            return None;
        }
        let format = Format::of(common, &metadata)?;
        if format.worktree_config && regular_file(&metadata.join("config.worktree"))?.is_some() {
            return None;
        }
        recognized_head(&metadata, &format)?;
        // A linked Worktree takes the shared configuration's bareness only
        // where each Worktree may have configuration of its own.
        let linked = regular_file(&metadata.join("commondir"))?.is_some();
        let bare = if linked && !format.worktree_config {
            None
        } else {
            format.bare
        };
        // Git runs in a Repository outright only where the root, its `.git`,
        // and the metadata it finds there are all the user's own.
        let owned = [&root, &root.join(".git"), &metadata]
            .into_iter()
            .all(|path| owned_by_current_user(path));
        (bare != Some(true) && owned).then_some(root)
    }

    /// Whether the disk alone shows that `rev-parse --show-toplevel` run at
    /// `path` would not answer `path`, so `path` is no Worktree's root: what
    /// a checkout whose directory is gone is asked on every observation poll
    /// for as long as a Session keeps it.
    ///
    /// Git cannot run where there is no directory. Where there is one with a
    /// regular `.git` file that names no existing metadata directory, Git
    /// refuses it without looking above it. Where there is one with no `.git`
    /// entry, Git looks to the directories above it for a Repository, and
    /// takes `path` for that Repository's work tree only where its
    /// configuration names a work tree of its own. So `path` is no root where
    /// no directory above it holds one, or where the nearest that does is one
    /// Git would run in with its work tree where it stands. Anything less
    /// plain is left to Git: a `.git` directory or readable pointer at `path`
    /// itself, a directory shaped like metadata on the way up, or a Repository
    /// above that this does not fully understand.
    pub(super) fn no_worktree_root(&self, path: &Path) -> bool {
        if directory_gone(path) {
            return true;
        }
        if !path.is_absolute() {
            return false;
        }
        for directory in path.ancestors() {
            // Git takes a directory shaped like metadata for a Repository's
            // own, whatever stands beside it.
            if directory.join("HEAD").exists() && directory.join("objects").exists() {
                return false;
            }
            match std::fs::symlink_metadata(directory.join(".git")) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Ok(_) if directory != path => return work_tree_stands_at(directory).is_some(),
                Ok(metadata) if metadata.is_file() => return broken_gitfile(path),
                _ => return false,
            }
        }
        true
    }

    /// Whether the disk alone shows that `root` cannot validate as a Worktree
    /// of `repository`: it is no Worktree's root at all, its path is not
    /// canonical (as a directory renamed in case alone on a case-insensitive
    /// filesystem, or replaced by a symlink, is not), or its `.git` entry
    /// plainly belongs to another Repository. Anything less plain is left to
    /// Git.
    pub(super) fn not_checkout_root(&self, root: &Path, repository: &RepositoryId) -> bool {
        let canonical = match crate::paths::canonical(root) {
            Ok(canonical) if canonical != root => return true,
            Ok(canonical) => canonical,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return true;
            }
            Err(_) => return false,
        };
        if self.no_worktree_root(&canonical) {
            return true;
        }
        work_tree_common(&canonical)
            .is_some_and(|common| RepositoryId::from_metadata("git", &common) != *repository)
    }

    fn packed_branches(
        &self,
        common: &Path,
        format: &Format,
    ) -> Option<Arc<HashMap<String, String>>> {
        let path = common.join("packed-refs");
        let stamp = match std::fs::metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.packed.lock().unwrap().remove(common);
                return Some(Arc::default());
            }
            Err(_) => return None,
            Ok(metadata) => Stamp::of(&metadata)?,
        };
        if let Some(branches) = self
            .packed
            .lock()
            .unwrap()
            .get(common, stamp, format.id_length)
        {
            return Some(branches);
        }
        // Stamped before reading: a file replaced in between is read again
        // next time, since its stamp no longer matches.
        let branches = match std::fs::read(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.packed.lock().unwrap().remove(common);
                return Some(Arc::default());
            }
            Err(_) => return None,
            Ok(bytes) => Arc::new(packed_branches(&bytes, format)?),
        };
        self.packed.lock().unwrap().insert(
            common.to_owned(),
            stamp,
            format.id_length,
            branches.clone(),
        );
        Some(branches)
    }

    #[cfg(test)]
    fn packed_cache_len(&self) -> usize {
        self.packed.lock().unwrap().entries.len()
    }

    #[cfg(test)]
    fn packed_cache_contains(&self, common: &Path) -> bool {
        self.packed.lock().unwrap().entries.contains_key(common)
    }
}

/// Whether there is no directory at `path` for Git to run in: nothing there,
/// something that is not a directory, or a path through something that is not
/// a directory. One that cannot be read is not known to be gone.
pub(super) fn directory_gone(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => !metadata.is_dir(),
        Err(error) => matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    }
}

/// Whether a regular `.git` file at `root` cannot lead Git to a Repository:
/// Git never walks past a `.git` file to enclosing directories, so one with no
/// `gitdir: ` path or whose target directory is gone always fails. A file that
/// cannot be read, or that holds a NUL (which Git stops reading at), is left
/// to Git.
fn broken_gitfile(root: &Path) -> bool {
    let Ok(pointer) = std::fs::read(root.join(".git")) else {
        return false;
    };
    if pointer.contains(&0) {
        return false;
    }
    let Some(target) = trim_line_ends(&pointer).strip_prefix(b"gitdir: ") else {
        return true;
    };
    if target.is_empty() {
        return true;
    }
    #[cfg(not(unix))]
    if std::str::from_utf8(target).is_err() {
        return false;
    }
    directory_gone(&root.join(path_from_bytes(target)))
}

/// The canonical shared metadata directory Git would report for `root` when
/// `root` carries a `.git` entry whose metadata and configuration the disk
/// reads whole: [`Format::of`] declines one whose configuration puts its work
/// tree elsewhere or includes another file.
fn work_tree_common(root: &Path) -> Option<PathBuf> {
    let metadata = crate::paths::canonical(metadata_directory(root)?).ok()?;
    let common = crate::paths::canonical(common_directory(&metadata)?).ok()?;
    let format = Format::of(&common, &metadata)?;
    recognized_head(&metadata, &format)?;
    Some(common)
}

/// Whether Git, finding `root`'s `.git` entry from a directory beneath it,
/// would take the metadata it leads to for a Repository's and `root` for its
/// work tree: [`Format::of`] declines one whose configuration puts its work
/// tree elsewhere.
fn work_tree_stands_at(root: &Path) -> Option<()> {
    work_tree_common(root).map(|_| ())
}

/// What `directory` is to Git, read for a Directory Browser listing, which
/// reads every directory it names and so is held to a bound: a Worktree's
/// root costs a look at its `.git` — a read where that is a file — a look
/// for its metadata's `commondir`, which tells a linked Worktree from a
/// main one, and one read of its HEAD; a directory shaped like a
/// Repository's own metadata costs a look at that shape, its HEAD, and its
/// configuration, which says whether it is bare, as [`listed_bare`] reads
/// them; and any other directory a look or two.
///
/// HEAD is read alone, never the refs it names, so a branch is named without
/// the commit it stands at and a detached commit is taken at the width of
/// either hash Git knows, without the configuration saying which. A bare
/// Repository carries no revision: it has no Worktree to stand on one, and
/// its HEAD names only the branch a clone of it would start on.
pub(in crate::source_control) fn listed_source_control(directory: &Path) -> DirectorySourceControl {
    if let Some(metadata) = metadata_directory(directory) {
        let revision = listed_head(&metadata);
        // A linked Worktree's metadata names the Repository's shared
        // metadata in a `commondir` file, where a main Worktree's own
        // metadata is the shared one.
        return if std::fs::symlink_metadata(metadata.join("commondir")).is_ok() {
            DirectorySourceControl::LinkedWorktreeRoot { revision }
        } else {
            DirectorySourceControl::RepositoryRoot { revision }
        };
    }
    if listed_bare(directory) {
        DirectorySourceControl::BareRepository
    } else {
        DirectorySourceControl::Plain
    }
}

/// Whether Git, asked in `directory`, would take it for a bare Repository's
/// metadata: shaped as Git requires metadata to be — a HEAD naming a ref or
/// a commit, beside `objects` and `refs` directories, which a Repository
/// keeping its refs in a reftable has too — with no configuration of its own
/// denying it is bare or giving it a work tree elsewhere.
///
/// Unlike [`Format::of`], this judges neither the Repository's format nor
/// how its refs are kept, since a listing reads no refs: the configuration
/// is read for those two settings alone, and only as far as it says them
/// itself. What a file it includes would say is left unsaid, as is what a
/// line that cannot be read would, or a configuration that is missing or
/// cannot be read at all, leaving its shape to decide; so one that says it
/// is not bare only through an include is still marked bare.
fn listed_bare(directory: &Path) -> bool {
    let within = |name| std::fs::metadata(directory.join(name)).is_ok_and(|m| m.is_dir());
    if !within("objects") || !within("refs") || !listed_recognized_head(directory) {
        return false;
    }
    let read = |name| {
        let mut config = Config::default();
        config.read_own(&regular_file(&directory.join(name))??);
        Some(config)
    };
    let Some(shared) = read("config") else {
        return true;
    };
    // Where each Worktree may have configuration of its own, a bare
    // Repository's settles its bareness after the shared file.
    let own = shared
        .worktree_config
        .then(|| read("config.worktree"))
        .flatten();
    let bare = own.as_ref().and_then(|own| own.bare).or(shared.bare);
    let work_tree = shared.work_tree || own.is_some_and(|own| own.work_tree);
    bare != Some(false) && !work_tree
}

/// The revision a Worktree's HEAD names, read from that file alone: the
/// branch it is on, without the commit, or the commit it is detached at.
/// `None` where HEAD names neither, as a reftable Repository's decoy HEAD
/// does.
fn listed_head(metadata: &Path) -> Option<CheckoutRevision> {
    let head = regular_file(&metadata.join("HEAD"))??;
    let head = trim_end(&head);
    let Some(target) = head.strip_prefix(b"ref:") else {
        return listed_commit(head).map(|commit| CheckoutRevision::Detached { commit });
    };
    let name = std::str::from_utf8(trim_start(target)).ok()?;
    let branch = name.strip_prefix("refs/heads/")?;
    valid_ref_name(name).then(|| CheckoutRevision::Branch {
        name: branch.to_owned(),
        commit: None,
    })
}

/// Whether Git would recognize `metadata` as metadata to run in by its
/// HEAD, as [`recognized_head`] reads it but with a commit read as
/// [`listed_commit`] reads one.
fn listed_recognized_head(metadata: &Path) -> bool {
    let Some(Some(head)) = regular_file(&metadata.join("HEAD")) else {
        return false;
    };
    let head = trim_end(&head);
    match head.strip_prefix(b"ref:") {
        Some(target) => trim_start(target).starts_with(b"refs/"),
        None => listed_commit(head).is_some(),
    }
}

/// A whole object id in either hash Git knows, as a listing reads a commit
/// from HEAD without the configuration saying which hash the Repository
/// uses.
fn listed_commit(id: &[u8]) -> Option<String> {
    let hex = id
        .iter()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte));
    let null = id.iter().all(|byte| *byte == b'0');
    (hex && !null && matches!(id.len(), 40 | 64)).then(|| String::from_utf8_lossy(id).into_owned())
}

/// Where a Worktree root keeps its own metadata: its `.git` directory, or
/// the directory its `.git` file points to.
fn metadata_directory(root: &Path) -> Option<PathBuf> {
    let entry = root.join(".git");
    let metadata = std::fs::metadata(&entry).ok()?;
    if metadata.is_dir() {
        return Some(entry);
    }
    if !metadata.is_file() {
        return None;
    }
    let pointer = std::fs::read(&entry).ok()?;
    let path = pointer_path(trim_line_ends(&pointer).strip_prefix(b"gitdir: ")?)?;
    Some(root.join(path))
}

/// The metadata a linked Worktree shares with its Repository, named by its
/// `commondir` file; a main Worktree's own metadata is the shared one.
fn common_directory(metadata: &Path) -> Option<PathBuf> {
    match regular_file(&metadata.join("commondir"))? {
        None => Some(metadata.to_owned()),
        Some(pointer) => Some(metadata.join(pointer_path(trim_line_ends(&pointer))?)),
    }
}

/// Whether Git would recognize `metadata` as metadata to run in, by a HEAD
/// of a ref's shape.
fn recognized_head(metadata: &Path, format: &Format) -> Option<()> {
    let head = regular_file(&metadata.join("HEAD"))??;
    let head = trim_end(&head);
    match head.strip_prefix(b"ref:") {
        Some(target) if trim_start(target).starts_with(b"refs/") => Some(()),
        Some(_) => None,
        None => format.object_id(head).map(|_| ()),
    }
}

/// Whether Git takes `path` for the user's own, as it requires of the
/// Repository it runs in: owned by the user Git runs as.
#[cfg(unix)]
fn owned_by_current_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let user = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.uid() == user)
}

/// Whether Git takes `path` for the user's own, as it requires of the
/// Repository it runs in: owned by the user Git runs as, or by the
/// Administrators group where that user is one of them.
#[cfg(windows)]
fn owned_by_current_user(path: &Path) -> bool {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        Foundation::{ERROR_SUCCESS, LocalFree},
        Security::{
            Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
            CheckTokenMembership, IsValidSid, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, WinBuiltinAdministratorsSid,
        },
    };
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let mut owner: PSID = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let read = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if read != ERROR_SUCCESS {
        return false;
    }
    let mut member = 0;
    let owned = !owner.is_null()
        && unsafe { IsValidSid(owner) } != 0
        && (current_user_is(owner)
            || (unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) } != 0
                && unsafe { CheckTokenMembership(ptr::null_mut(), owner, &mut member) } != 0
                && member != 0));
    // The owner lies within the descriptor, freed only once it is compared.
    unsafe { LocalFree(descriptor) };
    owned
}

/// Whether `sid` is the user this process runs as.
#[cfg(windows)]
fn current_user_is(sid: windows_sys::Win32::Security::PSID) -> bool {
    use windows_sys::Win32::Security::EqualSid;
    crate::runtime::CurrentWindowsUser::read()
        .is_ok_and(|user| unsafe { EqualSid(sid, user.sid()) } != 0)
}

/// Elsewhere ownership is left to Git to judge.
#[cfg(not(any(unix, windows)))]
fn owned_by_current_user(_path: &Path) -> bool {
    false
}

/// The path a pointer file names, unless it holds a NUL: Git would read the
/// path only as far as that.
fn pointer_path(bytes: &[u8]) -> Option<PathBuf> {
    (!bytes.contains(&0)).then(|| path_from_bytes(bytes))
}

/// A loose ref's object id: `Some(None)` where there is no loose ref by that
/// name, so that a packed one may stand; `None` where it cannot be read.
fn loose_ref(common: &Path, name: &str, format: &Format) -> Option<Option<String>> {
    let path = common.join(name);
    // A directory by that name holds other refs, never this one.
    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
        return Some(None);
    }
    match regular_file(&path)? {
        None => Some(None),
        Some(contents) => format.object_id(trim_end(&contents)).map(Some),
    }
}

/// The `refs/heads/` entries of a `packed-refs` file by name, or `None` for a
/// file Git itself would refuse: one that is unterminated, carries its header
/// anywhere but first, has a blank or unrecognized line, peels nothing, or
/// names a ref twice. A file its header calls sorted is searched by Git as
/// though it were, so one out of order is refused too: Git would miss refs
/// in it that a reading in full would find.
fn packed_branches(bytes: &[u8], format: &Format) -> Option<HashMap<String, String>> {
    let mut branches = HashMap::new();
    let mut names = std::collections::HashSet::new();
    let Some(body) = bytes.strip_suffix(b"\n") else {
        return bytes.is_empty().then(HashMap::new);
    };
    let mut sorted = false;
    let mut previous: Option<&str> = None;
    let mut peelable = false;
    for (index, line) in body.split(|byte| *byte == b'\n').enumerate() {
        if line.starts_with(b"#") {
            // Only a header, and only first.
            let traits = line
                .strip_prefix(b"# pack-refs with: ")
                .filter(|_| index == 0)?;
            sorted = traits
                .split(|byte| *byte == b' ')
                .any(|name| name == b"sorted");
            continue;
        }
        // The object a tag peels to follows its tag, once.
        if let Some(peeled) = line.strip_prefix(b"^") {
            format.object_id(peeled)?;
            if !std::mem::take(&mut peelable) {
                return None;
            }
            continue;
        }
        let space = line.iter().position(|byte| *byte == b' ')?;
        let id = format.object_id(&line[..space])?;
        let name = std::str::from_utf8(&line[space + 1..]).ok()?;
        if !valid_ref_name(name)
            || !names.insert(name)
            || (sorted && previous.is_some_and(|previous| previous >= name))
        {
            return None;
        }
        previous = Some(name);
        if name.starts_with("refs/heads/") {
            branches.insert(name.to_owned(), id);
        }
        peelable = true;
    }
    Some(branches)
}

/// Whether `name` is a ref name Git would accept, so anything else is left
/// to Git to judge.
fn valid_ref_name(name: &str) -> bool {
    !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("@{")
        && name != "@"
        && !name
            .bytes()
            .any(|byte| byte < 0x20 || byte == 0x7f || b" ~^:?*[\\".contains(&byte))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

/// A regular file's contents: `Some(None)` where there is none, and `None`
/// where something else stands there — a symlinked ref is an old spelling of
/// a symbolic one — or it cannot be read.
fn regular_file(path: &Path) -> Option<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(None),
        Ok(metadata) if metadata.is_file() => {}
        _ => return None,
    }
    match std::fs::read(path) {
        Ok(contents) => Some(Some(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// Whitespace as Git's own `isspace` knows it, which is narrower than
/// Unicode's or even ASCII's.
fn git_space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}
fn trim_end(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|byte| !git_space(byte))
        .map_or(0, |last| last + 1);
    &bytes[..end]
}
fn trim_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !git_space(byte))
        .unwrap_or(bytes.len());
    &bytes[start..]
}
/// A pointer file's path, which keeps any spaces it ends with.
fn trim_line_ends(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b'\n' | b'\r'))
        .map_or(0, |last| last + 1);
    &bytes[..end]
}

/// What a Repository's layout and configuration say about reading it, known
/// only where Git would read it too: its metadata has the objects and refs
/// Git recognizes it by, its refs are files, and its configuration parses and
/// names no repository format or extension this does not understand.
struct Format {
    /// The length of an object id in hexadecimal, by the Repository's hash.
    id_length: usize,
    bare: Option<bool>,
    /// Whether each Worktree has configuration of its own.
    worktree_config: bool,
}
impl Format {
    /// The format of the Repository whose shared metadata is `common`, read
    /// as from the Worktree whose own metadata is `metadata`.
    fn of(common: &Path, metadata: &Path) -> Option<Self> {
        let directory = |name| std::fs::metadata(common.join(name)).is_ok_and(|m| m.is_dir());
        // A reftable Repository leaves a decoy HEAD and ref files that would
        // only mislead; its refs are read by Git.
        if !directory("objects") || !directory("refs") || directory("reftable") {
            return None;
        }
        let mut config = Config::default();
        config.read(&regular_file(&common.join("config"))??)?;
        let mut format = config.format()?;
        // Per-Worktree configuration may settle bareness or move the work
        // tree, but Git takes the format from the shared file alone.
        if config.worktree_config
            && let Some(worktree) = regular_file(&metadata.join("config.worktree"))?
        {
            let mut overrides = Config::default();
            overrides.read(&worktree)?;
            if overrides.work_tree {
                return None;
            }
            format.bare = overrides.bare.or(format.bare);
        }
        Some(format)
    }

    /// A whole object id in this Repository's hash, spelled as Git spells it.
    fn object_id(&self, bytes: &[u8]) -> Option<String> {
        let hex = bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte));
        let null = bytes.iter().all(|byte| *byte == b'0');
        (hex && !null && bytes.len() == self.id_length)
            .then(|| String::from_utf8_lossy(bytes).into_owned())
    }
}

/// The settings of a Repository's own configuration that decide how it is
/// read. Reading the file whole declines one Git would refuse to parse, and
/// one whose settings could come from elsewhere: an include, or a continued
/// line.
#[derive(Default)]
struct Config {
    bare: Option<bool>,
    work_tree: bool,
    worktree_config: bool,
    version: Option<i64>,
    extensions: Vec<(String, Option<String>)>,
    /// The first `url` under `[remote "origin"]`, when the file names one.
    origin_url: Option<String>,
    /// Whether the file includes another, whose settings it would carry.
    includes: bool,
    /// Whether the file declares a `[url "..."]` rewrite section.
    url_rewrites: bool,
}
enum SectionState {
    Before,
    Unreadable,
    Inside {
        name: String,
        subsection: Option<String>,
    },
}

impl Config {
    fn read(&mut self, contents: &[u8]) -> Option<()> {
        self.read_lines(std::str::from_utf8(contents).ok()?, false)?;
        (!self.includes).then_some(())
    }

    /// Reads what `contents` says of these settings itself, as far as it
    /// can be read: a file it includes is passed over, a value continued
    /// onto the lines after it is read on to its end as Git reads it, and a
    /// line that still cannot be read says nothing, undoing nothing the rest
    /// of the file says.
    fn read_own(&mut self, contents: &[u8]) {
        self.read_lines(&String::from_utf8_lossy(contents), true);
    }

    /// Reads `contents` line by line, declining it at the first line that
    /// cannot be read unless `lenient`, which passes that line over.
    fn read_lines(&mut self, contents: &str, lenient: bool) -> Option<()> {
        let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
        let mut section = SectionState::Before;
        let mut lines = contents
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        while let Some(line) = lines.next() {
            let continued = lenient.then_some(&mut lines as &mut dyn Iterator<Item = &str>);
            if self.read_line(line, &mut section, continued).is_none() && !lenient {
                return None;
            }
        }
        Some(())
    }

    /// Reads one line within `section`, and the lines after it that a value
    /// continues onto from `continued`, a continued value being declined
    /// where it gives none.
    fn read_line<'a>(
        &mut self,
        line: &'a str,
        section: &mut SectionState,
        continued: Option<&mut dyn Iterator<Item = &'a str>>,
    ) -> Option<()> {
        let mut rest = line.trim_start_matches([' ', '\t']);
        if let Some(header) = rest.strip_prefix('[') {
            // What follows a header that cannot be read is not taken for
            // these settings.
            *section = SectionState::Unreadable;
            let (name, subsection, after) = section_header(header)?;
            self.includes |= name == "include" || name == "includeif";
            self.url_rewrites |= name == "url" && subsection.is_some();
            *section = SectionState::Inside { name, subsection };
            // A setting may follow its header on the same line.
            rest = after.trim_start_matches([' ', '\t']);
        }
        if rest.is_empty() || rest.starts_with(['#', ';']) {
            return Some(());
        }
        let (key, value) = setting(rest, continued)?;
        match section {
            SectionState::Before => return None,
            SectionState::Unreadable => {}
            SectionState::Inside { name, subsection } => {
                self.set(name, subsection.as_deref(), &key, value.as_deref())?;
            }
        }
        Some(())
    }

    fn set(
        &mut self,
        section: &str,
        subsection: Option<&str>,
        key: &str,
        value: Option<&str>,
    ) -> Option<()> {
        match (section, subsection, key) {
            ("core", None, "bare") => self.bare = Some(boolean(value)?),
            ("core", None, "worktree") => self.work_tree = true,
            ("core", None, "repositoryformatversion") => self.version = Some(value?.parse().ok()?),
            ("extensions", None, name) => {
                // Git refuses an extension whose value it cannot read.
                match name {
                    "worktreeconfig" => self.worktree_config = boolean(value)?,
                    "preciousobjects" | "relativeworktrees" => {
                        boolean(value)?;
                    }
                    "partialclone" | "objectformat" | "refstorage" => {
                        value?;
                    }
                    _ => {}
                }
                self.extensions
                    .push((name.to_owned(), value.map(str::to_owned)));
            }
            ("remote", Some("origin"), "url") => {
                let url = value?;
                if self.origin_url.is_none() {
                    self.origin_url = Some(url.to_owned());
                }
            }
            _ => {}
        }
        Some(())
    }

    /// The Repository's format, where Git would accept it and its refs are
    /// files: version 1 Repositories must understand every extension they
    /// name, and version 0 ones honor only a few.
    fn format(&self) -> Option<Format> {
        if self.work_tree {
            return None;
        }
        let version = self.version.unwrap_or(0);
        if version != 0 && version != 1 {
            return None;
        }
        let mut id_length = 40;
        for (name, value) in &self.extensions {
            match (version, name.as_str(), value.as_deref()) {
                (_, "noop" | "preciousobjects" | "partialclone" | "worktreeconfig", _) => {}
                (1, "noop-v1" | "relativeworktrees", _) => {}
                (1, "refstorage", Some("files")) => {}
                (1, "objectformat", Some("sha1")) => id_length = 40,
                (1, "objectformat", Some("sha256")) => id_length = 64,
                _ => return None,
            }
        }
        Some(Format {
            id_length,
            bare: self.bare,
            worktree_config: self.worktree_config,
        })
    }
}

/// A section header after its `[`: the section's name, lowercased, its
/// subsection if any, and what follows the `]`.
fn section_header(header: &str) -> Option<(String, Option<String>, &str)> {
    let end = header
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        .unwrap_or(header.len());
    let (name, rest) = header.split_at(end);
    let (base, dotted) = match name.split_once('.') {
        Some((base, sub)) => (base.to_ascii_lowercase(), Some(sub.to_ascii_lowercase())),
        None => (name.to_ascii_lowercase(), None),
    };
    if base.is_empty() {
        return None;
    }
    if let Some(rest) = rest.strip_prefix(']') {
        return Some((base, dotted, rest));
    }
    if dotted.is_some() {
        return None;
    }
    // `[section "subsection"]`, its subsection quoted with escapes.
    let quoted = rest
        .strip_prefix([' ', '\t'])?
        .trim_start_matches([' ', '\t'])
        .strip_prefix('"')?;
    let mut subsection = String::new();
    let mut chars = quoted.char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '\\' => match chars.next()?.1 {
                escaped @ ('\\' | '"') => subsection.push(escaped),
                _ => return None,
            },
            '"' => {
                return Some((
                    base,
                    Some(subsection),
                    quoted[index + 1..].strip_prefix(']')?,
                ));
            }
            c => subsection.push(c),
        }
    }
    None
}

/// A setting's lowercased key and its value: `None` for a key without one,
/// which Git reads as true and lets nothing follow, not even a comment. A
/// value continued past `line` is read on from `continued`.
fn setting<'a>(
    line: &'a str,
    continued: Option<&mut dyn Iterator<Item = &'a str>>,
) -> Option<(String, Option<String>)> {
    let end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(line.len());
    let (key, rest) = line.split_at(end);
    if !key.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let rest = rest.trim_start_matches([' ', '\t']);
    let value = match rest.strip_prefix('=') {
        Some(value) => Some(config_value(value, continued)?),
        None if rest.is_empty() => None,
        None => return None,
    };
    Some((key.to_ascii_lowercase(), value))
}

/// A value as Git reads one: quotes joined and removed, escapes resolved,
/// a trailing comment and unquoted outer spaces dropped. A backslash ending
/// the line continues the value onto the next, taken from `continued`, and
/// declined where that gives none. A value that cannot be read is still
/// read to its end, so that no line it continues onto is taken for another.
fn config_value<'a>(
    value: &'a str,
    mut continued: Option<&mut dyn Iterator<Item = &'a str>>,
) -> Option<String> {
    let mut read = String::new();
    let mut quoted = false;
    let mut readable = true;
    let mut spaces = 0;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if !quoted && (c == ' ' || c == '\t') {
            if !read.is_empty() {
                spaces += 1;
            }
            continue;
        }
        if !quoted && (c == '#' || c == ';') {
            break;
        }
        read.extend(std::iter::repeat_n(' ', std::mem::take(&mut spaces)));
        match c {
            '\\' => match chars.next() {
                Some('\\') => read.push('\\'),
                Some('"') => read.push('"'),
                Some('n') => read.push('\n'),
                Some('t') => read.push('\t'),
                Some('b') => read.push('\u{8}'),
                Some(_) => readable = false,
                // Git reads the end of the file as the end of a line.
                None => match continued.as_mut()?.next() {
                    Some(line) => chars = line.chars(),
                    None => break,
                },
            },
            '"' => quoted = !quoted,
            c => read.push(c),
        }
    }
    (readable && !quoted).then_some(read)
}

/// A boolean as Git spells one; a key without a value is true.
fn boolean(value: Option<&str>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    // Git also reads a number, in bases and with units and bounds of its own;
    // any but these plainest are left to it.
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" | "" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::OnDisk;
    use crate::protocol::CheckoutRevision;
    use crate::source_control::git::{
        Entry, GitSourceControl, canonical_checkout_path, parse_worktrees,
    };
    use std::path::{Path, PathBuf};

    /// Real Repositories, made by a Git that reads no configuration but its own.
    struct Fixture {
        _temporary: tempfile::TempDir,
        root: PathBuf,
        configuration: PathBuf,
        adapter: GitSourceControl,
    }
    impl Fixture {
        fn new() -> Self {
            let temporary = tempfile::tempdir().unwrap();
            let root = crate::paths::canonical(temporary.path()).unwrap();
            let configuration = root.join("gitconfig");
            std::fs::write(&configuration, "").unwrap();
            let adapter = GitSourceControl::default().with_configuration_file(&configuration);
            Self {
                _temporary: temporary,
                root,
                configuration,
                adapter,
            }
        }
        fn run(&self, directory: &Path, args: &[&str]) -> std::process::Output {
            let mut command = std::process::Command::new("git");
            command.arg("-C").arg(directory).args(args);
            for name in [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_COMMON_DIR",
                "GIT_INDEX_FILE",
            ] {
                command.env_remove(name);
            }
            command
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &self.configuration)
                .env("GIT_AUTHOR_NAME", "Shaman Test")
                .env("GIT_AUTHOR_EMAIL", "shaman@example.invalid")
                .env("GIT_COMMITTER_NAME", "Shaman Test")
                .env("GIT_COMMITTER_EMAIL", "shaman@example.invalid")
                .output()
                .unwrap()
        }
        fn git(&self, directory: &Path, args: &[&str]) {
            let output = self.run(directory, args);
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        /// Whether this Git offers what `args` asks of it; older ones lack
        /// some of the layouts below, which are then passed over.
        fn supports(&self, directory: &Path, args: &[&str]) -> bool {
            self.run(directory, args).status.success()
        }
        fn repository(&self, name: &str) -> PathBuf {
            let root = self.root.join(name);
            std::fs::create_dir_all(&root).unwrap();
            self.git(&root, &["init", "-b", "main"]);
            root
        }
        fn commit(&self, root: &Path) {
            self.git(
                root,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "commit",
                ],
            );
        }
        /// A linked Worktree of `repository` named `name`, added with `args`.
        fn worktree(&self, repository: &Path, name: &str, args: &[&str]) -> PathBuf {
            let root = self.root.join(name);
            let mut add = vec!["worktree", "add"];
            add.extend(args);
            add.push(root.to_str().unwrap());
            self.git(repository, &add);
            root
        }
        /// Whether this Git can initialize a Repository at `name` with `args`.
        fn initializes(&self, name: &str, args: &[&str]) -> Option<PathBuf> {
            let root = self.root.join(name);
            let mut init = vec!["init", "-b", "main"];
            init.extend(args);
            init.push(root.to_str().unwrap());
            self.supports(&self.root, &init).then_some(root)
        }
        /// What the disk says of a root, after asserting Git says the same.
        async fn agreed_revision(&self, on_disk: &OnDisk, root: &Path) -> CheckoutRevision {
            let read = on_disk.revision(root);
            assert!(read.is_some(), "{} was not read from disk", root.display());
            assert_eq!(
                read,
                self.adapter.git_revision(root).await.expect("Git runs"),
                "{}",
                root.display()
            );
            read.unwrap()
        }
        /// A root the disk declines, still read through Git as before.
        async fn declined_revision(
            &self,
            on_disk: &OnDisk,
            root: &Path,
        ) -> Option<CheckoutRevision> {
            assert_eq!(on_disk.revision(root), None, "{}", root.display());
            let read = self.adapter.read_revision(root).await.expect("Git runs");
            assert_eq!(
                read,
                self.adapter.git_revision(root).await.expect("Git runs")
            );
            read
        }
        /// The root the disk confirms `path` as a Worktree of the Repository
        /// whose shared metadata is `common` at, after asserting Git
        /// confirms the same.
        async fn agreed_root(&self, on_disk: &OnDisk, path: &Path, common: &Path) -> PathBuf {
            let read = on_disk.worktree_root(path, common);
            assert!(
                read.is_some(),
                "{} was not confirmed from disk",
                path.display()
            );
            assert_eq!(
                read,
                self.git_root(path, common).await,
                "{}",
                path.display()
            );
            read.unwrap()
        }
        /// The root Git alone confirms `path` as a Worktree of the Repository
        /// whose shared metadata is `common` at.
        async fn git_root(&self, path: &Path, common: &Path) -> Option<PathBuf> {
            self.adapter
                .git_root_layout(path)
                .await
                .expect("Git runs")
                .filter(|(_, found)| found == common)
                .map(|(root, _)| root)
        }
        /// Asserts the disk shows `path` to be no Worktree's root, and that
        /// Git says the same.
        async fn agreed_no_root(&self, on_disk: &OnDisk, path: &Path) {
            assert!(
                on_disk.no_worktree_root(path),
                "{} was not told from disk",
                path.display()
            );
            assert_eq!(
                self.adapter.git_root_layout(path).await.expect("Git runs"),
                None,
                "{}",
                path.display()
            );
        }
        /// What Git makes of a path the disk does not show to be no root.
        async fn undecided_root(&self, on_disk: &OnDisk, path: &Path) -> Option<PathBuf> {
            assert!(!on_disk.no_worktree_root(path), "{}", path.display());
            let layout = self.adapter.git_root_layout(path).await.expect("Git runs");
            layout.map(|(root, _)| root)
        }
        /// What Git makes of a root the disk declines to confirm.
        async fn declined_root(
            &self,
            on_disk: &OnDisk,
            path: &Path,
            common: &Path,
        ) -> Option<PathBuf> {
            assert_eq!(
                on_disk.worktree_root(path, common),
                None,
                "{}",
                path.display()
            );
            self.git_root(path, common).await
        }
        async fn git_listing(&self, common: &Path) -> Option<Vec<Entry>> {
            let output = self
                .adapter
                .command(common, &["worktree", "list", "--porcelain", "-z"])
                .await
                .unwrap();
            output
                .status
                .success()
                .then(|| parse_worktrees(&output.stdout))
        }
        /// Asserts the disk names the same Worktrees Git lists, in the same
        /// roles.
        async fn agreed_listing(&self, on_disk: &OnDisk, common: &Path) {
            let read = on_disk
                .worktrees(common)
                .unwrap_or_else(|| panic!("{} was not listed from disk", common.display()));
            let listed = self.git_listing(common).await.unwrap();
            let named = |entries: &[Entry]| {
                let mut named = entries
                    .iter()
                    .map(|entry| (canonical_checkout_path(&entry.root), entry.bare))
                    .collect::<Vec<_>>();
                named[1..].sort();
                named
            };
            assert_eq!(named(&read), named(&listed), "{}", common.display());
        }
    }

    /// What `act` answers, and how many Git commands it ran, by the Log each
    /// one leaves.
    async fn counting_git<T>(act: impl std::future::Future<Output = T>) -> (T, usize) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("git.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(std::sync::Arc::new(std::fs::File::create(&path).unwrap()))
            .finish();
        let answered = {
            let _log = tracing::subscriber::set_default(subscriber);
            act.await
        };
        let log = std::fs::read_to_string(path).unwrap();
        let commands = log
            .lines()
            .filter(|line| line.contains("Git command"))
            .count();
        (answered, commands)
    }

    fn branch(name: &str, commit: Option<&str>) -> CheckoutRevision {
        CheckoutRevision::Branch {
            name: name.to_owned(),
            commit: commit.map(str::to_owned),
        }
    }
    fn commit_of(revision: &CheckoutRevision) -> &str {
        match revision {
            CheckoutRevision::Branch { commit, .. } => commit.as_deref().unwrap(),
            CheckoutRevision::Detached { commit } => commit,
            CheckoutRevision::Unknown => panic!("a revision of a kind this build does not know"),
        }
    }

    #[tokio::test]
    async fn reads_branch_and_commit_as_git_does_whether_loose_or_packed() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        let heads = main.join(".git").join("refs").join("heads");
        assert_eq!(
            fixture.agreed_revision(&on_disk, &main).await,
            branch("main", None),
            "an unborn branch has no commit"
        );
        fixture.commit(&main);
        let loose = fixture.agreed_revision(&on_disk, &main).await;
        fixture.git(&main, &["pack-refs", "--all"]);
        assert!(!heads.join("main").exists());
        assert_eq!(fixture.agreed_revision(&on_disk, &main).await, loose);
        // A loose ref stands over the packed one it has moved on from.
        fixture.commit(&main);
        assert!(heads.join("main").exists());
        let moved = fixture.agreed_revision(&on_disk, &main).await;
        assert_ne!(commit_of(&moved), commit_of(&loose));
        // Packing again rewrites the packed refs the reader has already read.
        fixture.git(&main, &["pack-refs", "--all"]);
        assert_eq!(fixture.agreed_revision(&on_disk, &main).await, moved);
        // An annotated tag is packed with the commit it peels to.
        fixture.git(&main, &["tag", "-a", "-m", "tag", "v1"]);
        fixture.git(&main, &["pack-refs", "--all"]);
        assert_eq!(fixture.agreed_revision(&on_disk, &main).await, moved);
        fixture.git(&main, &["checkout", "-q", "-b", "feature/nested-name"]);
        assert_eq!(
            fixture.agreed_revision(&on_disk, &main).await,
            branch("feature/nested-name", Some(commit_of(&moved)))
        );
        fixture.git(&main, &["checkout", "-q", "--detach"]);
        assert_eq!(
            fixture.agreed_revision(&on_disk, &main).await,
            CheckoutRevision::Detached {
                commit: commit_of(&moved).to_owned()
            }
        );
    }

    #[tokio::test]
    async fn reads_linked_and_separately_kept_worktrees_as_git_does() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        assert!(matches!(
            fixture.agreed_revision(&on_disk, &topic).await,
            CheckoutRevision::Branch { name, commit: Some(_) } if name == "topic"
        ));
        let detached = fixture.worktree(&main, "detached", &["--detach"]);
        assert!(matches!(
            fixture.agreed_revision(&on_disk, &detached).await,
            CheckoutRevision::Detached { .. }
        ));
        let relative = fixture.root.join("relative");
        if fixture.supports(
            &main,
            &[
                "worktree",
                "add",
                "--relative-paths",
                "-b",
                "relative",
                relative.to_str().unwrap(),
            ],
        ) {
            fixture.agreed_revision(&on_disk, &relative).await;
        }
        let metadata = fixture.root.join("separate-metadata");
        let separate = fixture
            .initializes(
                "separate",
                &["--separate-git-dir", metadata.to_str().unwrap()],
            )
            .unwrap();
        fixture.commit(&separate);
        fixture.agreed_revision(&on_disk, &separate).await;
        if let Some(sha256) = fixture.initializes("sha256", &["--object-format=sha256"]) {
            fixture.commit(&sha256);
            let revision = fixture.agreed_revision(&on_disk, &sha256).await;
            assert_eq!(commit_of(&revision).len(), 64);
        }
    }

    #[tokio::test]
    async fn declines_what_it_cannot_read_as_git_would_and_leaves_it_to_git() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let metadata = main.join(".git");
        let committed = fixture.agreed_revision(&on_disk, &main).await;
        // A branch that is itself symbolic is resolved by Git alone, which
        // follows it to the branch it names.
        fixture.git(
            &main,
            &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
        );
        fixture.git(&main, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
        assert_eq!(
            fixture.declined_revision(&on_disk, &main).await,
            Some(committed.clone())
        );
        fixture.git(&main, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let head = std::fs::read(metadata.join("HEAD")).unwrap();
        for unreadable in [
            &b"ref: refs/tags/v1\n"[..],
            b"ref: refs/heads/.hidden\n",
            b"ref: refs/heads/a..b\n",
            "ref:\u{a0}refs/heads/main\n".as_bytes(),
            b"not a revision\n",
            b"0000000000000000000000000000000000000000\n",
        ] {
            std::fs::write(metadata.join("HEAD"), unreadable).unwrap();
            fixture.declined_revision(&on_disk, &main).await;
        }
        std::fs::remove_file(metadata.join("HEAD")).unwrap();
        assert_eq!(fixture.declined_revision(&on_disk, &main).await, None);
        std::fs::write(metadata.join("HEAD"), &head).unwrap();
        // A loose ref Git would refuse, including one of another hash's width.
        let reference = metadata.join("refs").join("heads").join("main");
        let tip = std::fs::read_to_string(&reference).unwrap();
        let tip = tip.trim_end();
        for unreadable in [
            format!("{tip} trailing\n"),
            format!("{tip}{}\n", &tip[..24]),
        ] {
            std::fs::write(&reference, unreadable).unwrap();
            fixture.declined_revision(&on_disk, &main).await;
        }
        std::fs::write(&reference, format!("{tip}\n")).unwrap();
        fixture.agreed_revision(&on_disk, &main).await;
        // Refs kept in a reftable are not files at all.
        if let Some(reftable) = fixture.initializes("reftable", &["--ref-format=reftable"]) {
            assert_eq!(
                fixture.declined_revision(&on_disk, &reftable).await,
                Some(branch("main", None))
            );
            fixture.commit(&reftable);
            assert!(matches!(
                fixture.declined_revision(&on_disk, &reftable).await,
                Some(CheckoutRevision::Branch {
                    commit: Some(_),
                    ..
                })
            ));
        }
    }

    #[tokio::test]
    async fn declines_packed_refs_git_would_refuse() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        fixture.commit(&main);
        fixture.git(&main, &["branch", "aaa", "HEAD~1"]);
        fixture.git(&main, &["branch", "zzz"]);
        fixture.git(&main, &["pack-refs", "--all"]);
        let common = main.join(".git");
        let packed = common.join("packed-refs");
        let contents = std::fs::read_to_string(&packed).unwrap();
        let (header, refs) = contents.split_once('\n').unwrap();
        assert!(header.contains(" sorted"), "{header}");
        let tip = refs.split(' ').next().unwrap();
        let reversed = refs.lines().rev().collect::<Vec<_>>().join("\n");
        for (case, unreadable) in [
            (
                "a sorted file out of order",
                format!("{header}\n{reversed}\n"),
            ),
            ("an unterminated line", contents.trim_end().to_owned()),
            ("a blank line", format!("{contents}\n")),
            ("a header out of place", format!("{refs}{header}\n")),
            ("a comment", format!("{header}\n# note\n{refs}")),
            ("a peel of nothing", format!("{header}\n^{tip}\n{refs}")),
            ("a peel of a peel", format!("{contents}^{tip}\n^{tip}\n")),
            ("a ref named twice", format!("{contents}{refs}")),
        ] {
            std::fs::write(&packed, unreadable).unwrap();
            assert_eq!(on_disk.revision(&main), None, "{case}");
            fixture.declined_revision(&on_disk, &main).await;
            // Git's listing reads every Worktree's HEAD through them too.
            assert!(on_disk.worktrees(&common).is_none(), "{case}");
        }
        std::fs::write(&packed, &contents).unwrap();
        #[cfg_attr(not(unix), expect(unused_variables))]
        let read = fixture.agreed_revision(&on_disk, &main).await;
        // A file rewritten in place with its modification time set back is
        // still told apart by the time of its change, where there is one.
        #[cfg(unix)]
        {
            let modified = std::fs::metadata(&packed).unwrap().modified().unwrap();
            let rewritten = contents.replace(
                &format!("{} refs/heads/main", commit_of(&read)),
                &format!("{tip} refs/heads/main"),
            );
            assert_ne!(rewritten, contents);
            std::fs::write(&packed, &rewritten).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&packed)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            assert_eq!(
                fixture.agreed_revision(&on_disk, &main).await,
                branch("main", Some(tip))
            );
            std::fs::write(&packed, &contents).unwrap();
        }
        // Packed refs already read are not taken at another hash's width.
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        std::fs::write(
            common.join("config"),
            format!(
                "{config}[core]\n\trepositoryformatversion = 1\n\
                 [extensions]\n\tobjectFormat = sha256\n"
            ),
        )
        .unwrap();
        assert_eq!(on_disk.revision(&main), None);
    }

    #[tokio::test]
    async fn declines_configuration_git_would_refuse_or_read_from_elsewhere() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let common = main.join(".git");
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        for (case, addition) in [
            ("an included file", "[include]\n\tpath = elsewhere\n"),
            (
                "a conditional include",
                "[includeIf \"gitdir:/\"]\n\tpath = elsewhere\n",
            ),
            ("a separate work tree", "[core]\n\tworktree = elsewhere\n"),
            ("a continued line", "[user]\n\tname = a \\\n\tbare = true\n"),
            ("an unterminated quote", "[user]\n\tname = \"a\n"),
            ("an unknown escape", "[user]\n\tname = a\\q\n"),
            ("an unparsable line", "[user]\n\tname : a\n"),
            ("an unparsable boolean", "[core]\n\tbare = maybe\n"),
            ("reftable refs", "[extensions]\n\trefStorage = reftable\n"),
            (
                "an unknown extension",
                "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tunknown = true\n",
            ),
            (
                "an unknown repository format",
                "[core]\n\trepositoryformatversion = 2\n",
            ),
            ("a comment after a bare key", "[core]\n\tbare # comment\n"),
            (
                "an unreadable extension",
                "[extensions]\n\tpreciousObjects = maybe\n",
            ),
            (
                "an extension wanting a value",
                "[extensions]\n\tpartialClone\n",
            ),
            ("a number Git reads its own way", "[core]\n\tbare = 08\n"),
        ] {
            std::fs::write(common.join("config"), format!("{config}{addition}")).unwrap();
            assert_eq!(on_disk.revision(&main), None, "{case}");
            assert!(on_disk.worktrees(&common).is_none(), "{case}");
        }
        // What Git reads alike, however it is spelled, the disk reads too.
        for addition in [
            "[core] bare = \"fal\"se ; a comment\n",
            "[user \"sub\\\"section\"]\n\tname = \"a # b\"\n",
            "[Core]\n\tBare\n[core]\n\tbare = off\n",
        ] {
            std::fs::write(common.join("config"), format!("{config}{addition}")).unwrap();
            fixture.agreed_revision(&on_disk, &main).await;
            fixture.agreed_listing(&on_disk, &common).await;
        }
        // Where the configuration leaves bareness unsaid, Git decides it from
        // where it runs, so the disk does not.
        std::fs::write(common.join("config"), &config).unwrap();
        fixture.git(&main, &["config", "--unset", "core.bare"]);
        assert!(on_disk.worktrees(&common).is_none());
        // Per-Worktree configuration may settle it instead.
        fixture.git(&main, &["config", "extensions.worktreeConfig", "true"]);
        std::fs::write(common.join("config.worktree"), "[core]\n\tbare = false\n").unwrap();
        fixture.agreed_listing(&on_disk, &common).await;
        std::fs::write(common.join("config.worktree"), "[core]\n\tbare = true\n").unwrap();
        fixture.agreed_listing(&on_disk, &common).await;
        std::fs::write(common.join("config.worktree"), "[core\n").unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        // But never the repository format, which Git reads from the shared
        // configuration alone.
        let shared = std::fs::read_to_string(common.join("config")).unwrap();
        std::fs::write(
            common.join("config"),
            format!("{shared}[core]\n\trepositoryformatversion = 999\n"),
        )
        .unwrap();
        std::fs::write(
            common.join("config.worktree"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        assert_eq!(on_disk.revision(&main), None);
        std::fs::remove_file(common.join("config")).unwrap();
        assert!(on_disk.worktrees(&common).is_none());
    }

    #[tokio::test]
    async fn lists_the_worktrees_git_lists() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        let common = main.join(".git");
        fixture.agreed_listing(&on_disk, &common).await;
        fixture.commit(&main);
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        fixture.worktree(&main, "detached", &["--detach"]);
        let locked = fixture.worktree(&main, "locked", &["-b", "locked"]);
        fixture.git(&main, &["worktree", "lock", locked.to_str().unwrap()]);
        fixture.supports(
            &main,
            &[
                "worktree",
                "add",
                "--relative-paths",
                "-b",
                "relative",
                fixture.root.join("relative").to_str().unwrap(),
            ],
        );
        fixture.agreed_listing(&on_disk, &common).await;
        // A Worktree whose directory has gone is still listed until pruned.
        std::fs::remove_dir_all(&topic).unwrap();
        fixture.agreed_listing(&on_disk, &common).await;
        fixture.git(&main, &["worktree", "prune"]);
        fixture.agreed_listing(&on_disk, &common).await;
        // A stray file among the Worktrees' metadata names none.
        std::fs::write(common.join("worktrees").join("stray"), "").unwrap();
        fixture.agreed_listing(&on_disk, &common).await;
        fixture.git(&main, &["config", "core.bare", "true"]);
        fixture.agreed_listing(&on_disk, &common).await;
        fixture.git(&common, &["config", "core.bare", "false"]);
        let bare = fixture.root.join("bare.git");
        fixture.git(
            &fixture.root,
            &[
                "clone",
                "-q",
                "--bare",
                main.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        fixture.agreed_listing(&on_disk, &bare).await;
        fixture.worktree(&bare, "from-bare", &["-b", "from-bare"]);
        fixture.agreed_listing(&on_disk, &bare).await;
    }

    #[tokio::test]
    async fn declines_to_list_what_git_could_not_list() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let common = main.join(".git");
        let locked = fixture.worktree(&main, "locked", &["-b", "locked"]);
        let metadata = common.join("worktrees").join("locked");
        fixture.agreed_listing(&on_disk, &common).await;
        // A lock that cannot be read fails Git's listing; one standing as a
        // directory cannot be read on any platform.
        std::fs::create_dir(metadata.join("locked")).unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        assert!(fixture.git_listing(&common).await.is_none());
        std::fs::remove_dir(metadata.join("locked")).unwrap();
        // A pointer that cannot be read is left for Git to judge.
        let pointer = std::fs::read(metadata.join("gitdir")).unwrap();
        std::fs::remove_file(metadata.join("gitdir")).unwrap();
        std::fs::create_dir(metadata.join("gitdir")).unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        std::fs::remove_dir(metadata.join("gitdir")).unwrap();
        // So is one Git would read only in part, or as no path at all.
        for unreadable in [&b"\n"[..], b"/elsewhere\0/.git\n"] {
            std::fs::write(metadata.join("gitdir"), unreadable).unwrap();
            assert!(on_disk.worktrees(&common).is_none());
        }
        std::fs::write(metadata.join("gitdir"), pointer).unwrap();
        fixture.agreed_listing(&on_disk, &common).await;
        // Without a HEAD, or objects, Git does not know the metadata at all.
        let head = std::fs::read(common.join("HEAD")).unwrap();
        std::fs::remove_file(common.join("HEAD")).unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        std::fs::write(common.join("HEAD"), "ref: elsewhere\n").unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        std::fs::write(common.join("HEAD"), head).unwrap();
        std::fs::rename(common.join("objects"), main.join("objects")).unwrap();
        assert!(on_disk.worktrees(&common).is_none());
        assert_eq!(fixture.declined_revision(&on_disk, &locked).await, None);
        std::fs::rename(main.join("objects"), common.join("objects")).unwrap();
        fixture.agreed_listing(&on_disk, &common).await;
    }

    #[tokio::test]
    async fn confirms_worktree_roots_as_git_does() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        let common = main.join(".git");
        assert_eq!(
            fixture.agreed_root(&on_disk, &main, &common).await,
            main,
            "an unborn main Worktree"
        );
        fixture.commit(&main);
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        assert_eq!(fixture.agreed_root(&on_disk, &topic, &common).await, topic);
        let detached = fixture.worktree(&main, "detached", &["--detach"]);
        fixture.agreed_root(&on_disk, &detached, &common).await;
        let relative = fixture.root.join("relative");
        if fixture.supports(
            &main,
            &[
                "worktree",
                "add",
                "--relative-paths",
                "-b",
                "relative",
                relative.to_str().unwrap(),
            ],
        ) {
            assert_eq!(
                fixture.agreed_root(&on_disk, &relative, &common).await,
                relative
            );
        }
        // A pointer with Windows line ends, or a root spelled another way,
        // names the same Worktree.
        let pointer = std::fs::read_to_string(topic.join(".git")).unwrap();
        std::fs::write(topic.join(".git"), format!("{}\r\n", pointer.trim_end())).unwrap();
        fixture.agreed_root(&on_disk, &topic, &common).await;
        let waypoint = topic.join("..").join("topic");
        assert_eq!(
            fixture.agreed_root(&on_disk, &waypoint, &common).await,
            topic
        );
        // A bare Repository's linked Worktree is a work tree all the same,
        // though the Repository's own metadata is none.
        let bare = fixture.root.join("bare.git");
        fixture.git(
            &fixture.root,
            &[
                "clone",
                "-q",
                "--bare",
                main.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        let from_bare = fixture.worktree(&bare, "from-bare", &["-b", "from-bare"]);
        fixture.agreed_root(&on_disk, &from_bare, &bare).await;
        assert_eq!(fixture.declined_root(&on_disk, &bare, &bare).await, None);
        // So with separately kept metadata, which Git lists in place of the
        // main Worktree it cannot name.
        let metadata = fixture.root.join("separate-metadata");
        let separate = fixture
            .initializes(
                "separate",
                &["--separate-git-dir", metadata.to_str().unwrap()],
            )
            .unwrap();
        fixture.agreed_root(&on_disk, &separate, &metadata).await;
        assert_eq!(
            fixture.declined_root(&on_disk, &metadata, &metadata).await,
            None
        );
        // Neither a directory within a Worktree, another Repository's root,
        // nor a root of another Repository than the one asked about is one.
        let inside = topic.join("inside");
        std::fs::create_dir(&inside).unwrap();
        assert_eq!(
            fixture.declined_root(&on_disk, &inside, &common).await,
            None
        );
        let other = fixture.repository("other");
        assert_eq!(fixture.declined_root(&on_disk, &other, &common).await, None);
        assert_eq!(fixture.declined_root(&on_disk, &topic, &bare).await, None);
        // Nor is a Worktree gone, or replaced by a plain directory.
        std::fs::remove_dir_all(&detached).unwrap();
        assert_eq!(
            fixture.declined_root(&on_disk, &detached, &common).await,
            None
        );
        std::fs::create_dir(&detached).unwrap();
        assert_eq!(
            fixture.declined_root(&on_disk, &detached, &common).await,
            None
        );
    }

    #[tokio::test]
    async fn tells_what_is_no_worktree_root_as_git_does() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let common = main.join(".git");
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        let nested = fixture.worktree(&main, "main/.worktrees/nested", &["-b", "nested"]);
        // A root with a `.git` entry is Git's to confirm, as metadata is.
        for root in [&main, &topic, &nested] {
            assert_eq!(
                fixture.undecided_root(&on_disk, root).await.as_ref(),
                Some(root)
            );
        }
        assert_eq!(fixture.undecided_root(&on_disk, &common).await, None);
        // A directory in no Repository is no root, nor is one within a
        // Worktree, whose root stands above it.
        let plain = fixture.root.join("plain");
        std::fs::create_dir(&plain).unwrap();
        let inside = main.join("inside");
        std::fs::create_dir(&inside).unwrap();
        let within_linked = topic.join("inside");
        std::fs::create_dir(&within_linked).unwrap();
        for directory in [&plain, &inside, &within_linked] {
            fixture.agreed_no_root(&on_disk, directory).await;
        }
        // A Worktree gone is none, whatever stands where it stood: nothing,
        // a file, or a directory left with what was not Git's to remove.
        for gone in [&topic, &nested] {
            std::fs::remove_dir_all(gone).unwrap();
            fixture.agreed_no_root(&on_disk, gone).await;
            std::fs::write(gone, "").unwrap();
            fixture.agreed_no_root(&on_disk, gone).await;
            std::fs::remove_file(gone).unwrap();
            std::fs::create_dir(gone).unwrap();
            std::fs::write(gone.join("left"), "").unwrap();
            fixture.agreed_no_root(&on_disk, gone).await;
        }
        // A Repository above whose configuration the disk cannot read whole
        // is Git's to judge, and one that puts its work tree at the directory
        // makes a root of it.
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        std::fs::write(
            common.join("config"),
            format!("{config}[include]\n\tpath = elsewhere\n"),
        )
        .unwrap();
        assert_eq!(fixture.undecided_root(&on_disk, &inside).await, None);
        std::fs::write(common.join("config"), &config).unwrap();
        fixture.git(
            &main,
            &["config", "core.worktree", inside.to_str().unwrap()],
        );
        assert_eq!(
            fixture.undecided_root(&on_disk, &inside).await,
            Some(inside.clone())
        );
        std::fs::write(common.join("config"), &config).unwrap();
        fixture.agreed_no_root(&on_disk, &inside).await;
        // With the Repository itself gone there is nowhere for Git to run.
        std::fs::remove_dir_all(&main).unwrap();
        assert!(super::directory_gone(&common));
        for gone in [&main, &inside, &common] {
            fixture.agreed_no_root(&on_disk, gone).await;
        }
    }

    #[tokio::test]
    async fn observation_asks_git_nothing_of_what_is_gone() {
        use crate::{protocol::SourceControlAvailability, source_control::SourceControl};
        let fixture = Fixture::new();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        let resolved = fixture.adapter.discover(&main).await;
        let repository = resolved.workspace.repository.clone().unwrap();
        let checkout = |root: &Path| {
            let found = resolved
                .checkouts
                .iter()
                .find(|checkout| checkout.association.root == root);
            found.unwrap().association.clone()
        };
        let (main_checkout, topic_checkout) = (checkout(&main), checkout(&topic));
        // Git confirms a root once, and each poll after reads it from disk.
        let (reading, commands) = counting_git(fixture.adapter.observe(&topic_checkout)).await;
        assert_eq!(reading.availability, SourceControlAvailability::Available);
        assert_eq!(commands, 1);
        let (reading, commands) = counting_git(fixture.adapter.observe(&topic_checkout)).await;
        assert_eq!(reading.availability, SourceControlAvailability::Available);
        assert_eq!(commands, 0);
        // A Worktree removed while a Session keeps it is polled as before,
        // and so is whatever comes to stand where it stood.
        std::fs::remove_dir_all(&topic).unwrap();
        for replaced in [false, true] {
            if replaced {
                std::fs::create_dir(&topic).unwrap();
            }
            for _ in 0..2 {
                let (reading, commands) =
                    counting_git(fixture.adapter.observe(&topic_checkout)).await;
                assert_eq!(
                    reading.availability,
                    SourceControlAvailability::Unavailable {
                        reason: "The known checkout is missing or unreadable".to_owned()
                    }
                );
                assert_eq!(reading.revision, None);
                assert_eq!(commands, 0, "replaced: {replaced}");
            }
        }
        let (listed, commands) = counting_git(fixture.adapter.list_checkouts(&repository)).await;
        assert_eq!(listed.unwrap().len(), 2, "its registration still names it");
        assert_eq!(commands, 0);
        // So with the whole Repository gone, whose listing then fails rather
        // than naming no Worktrees.
        std::fs::remove_dir_all(&main).unwrap();
        let (listed, commands) = counting_git(fixture.adapter.list_checkouts(&repository)).await;
        assert!(
            listed
                .as_ref()
                .is_err_and(|error| error.starts_with("Git Worktree listing failed: ")),
            "{listed:?}"
        );
        assert_eq!(commands, 0);
        let (reading, commands) = counting_git(fixture.adapter.observe(&main_checkout)).await;
        assert!(matches!(
            reading.availability,
            SourceControlAvailability::Unavailable { .. }
        ));
        assert_eq!(commands, 0);
    }

    #[tokio::test]
    async fn tells_broken_gitfile_and_file_ancestor_as_git_does() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let common = main.join(".git");
        let regular_file = fixture.root.join("not-a-directory");
        std::fs::write(&regular_file, "").unwrap();
        let missing = fixture.root.join("missing-metadata");
        // A regular `.git` file that names no existing metadata directory fails
        // Git even when nested inside another Repository.
        let cases: &[(&str, Vec<u8>)] = &[
            ("empty", Vec::new()),
            ("garbage", b"not a gitfile\n".to_vec()),
            ("empty-target", b"gitdir: \n".to_vec()),
            (
                "missing-target",
                format!("gitdir: {}\n", missing.display()).into_bytes(),
            ),
            (
                "file-target",
                format!("gitdir: {}\n", regular_file.display()).into_bytes(),
            ),
        ];
        for (prefix, parent) in [("standalone", fixture.root.as_path()), ("nested", &main)] {
            for (name, contents) in cases {
                let directory = parent.join(format!("{prefix}-{name}"));
                std::fs::create_dir(&directory).unwrap();
                std::fs::write(directory.join(".git"), contents).unwrap();
                fixture.agreed_no_root(&on_disk, &directory).await;
            }
        }
        // Git stops reading a `.git` file at a NUL byte, so one holding a NUL
        // before a valid path is left to Git rather than dismissed from disk.
        let with_nul = fixture.root.join("with-nul");
        std::fs::create_dir(&with_nul).unwrap();
        let mut nul_pointer = format!("gitdir: {}", common.display()).into_bytes();
        nul_pointer.extend_from_slice(b"\0ignored\n");
        std::fs::write(with_nul.join(".git"), nul_pointer).unwrap();
        assert_eq!(
            fixture.undecided_root(&on_disk, &with_nul).await,
            Some(with_nul.clone())
        );
        // Replacing a Repository with a regular file leaves its former
        // `.git` and nested paths behind a non-directory ancestor.
        let inside = main.join("inside");
        std::fs::create_dir(&inside).unwrap();
        std::fs::remove_dir_all(&main).unwrap();
        std::fs::write(&main, "").unwrap();
        assert!(super::directory_gone(&common));
        for gone in [&main, &inside, &common] {
            fixture.agreed_no_root(&on_disk, gone).await;
        }
    }

    #[tokio::test]
    async fn observation_asks_git_nothing_of_replaced_or_non_canonical_roots() {
        use crate::{
            protocol::{CheckoutId, SourceControlAvailability},
            source_control::SourceControl,
        };
        let fixture = Fixture::new();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        let other = fixture.repository("other");
        fixture.commit(&other);
        let resolved = fixture.adapter.discover(&main).await;
        let repository = resolved.workspace.repository.clone().unwrap();
        let checkout = |root: &Path| {
            resolved
                .checkouts
                .iter()
                .find(|checkout| checkout.association.root == root)
                .unwrap()
                .association
                .clone()
        };
        let (main_checkout, topic_checkout) = (checkout(&main), checkout(&topic));
        let assert_unavailable_without_git =
            async |checkout: &crate::protocol::CheckoutAssociation, label: &str| {
                for poll in 0..2 {
                    let (reading, commands) = counting_git(fixture.adapter.observe(checkout)).await;
                    assert_eq!(
                        reading.availability,
                        SourceControlAvailability::Unavailable {
                            reason: "The known checkout is missing or unreadable".to_owned()
                        },
                        "{label} poll {poll}"
                    );
                    assert_eq!(reading.revision, None, "{label} poll {poll}");
                    assert_eq!(commands, 0, "{label} poll {poll}");
                }
            };
        // A valid root spelled with a trailing separator still validates once
        // and reads from disk on subsequent polls.
        let mut trailing = topic_checkout.clone();
        trailing.root = PathBuf::from(format!("{}{}", topic.display(), std::path::MAIN_SEPARATOR));
        trailing.id = CheckoutId::from_root(&trailing.repository, &trailing.root);
        let (reading, commands) = counting_git(fixture.adapter.observe(&trailing)).await;
        assert_eq!(reading.availability, SourceControlAvailability::Available);
        assert_eq!(commands, 1);
        let (reading, commands) = counting_git(fixture.adapter.observe(&trailing)).await;
        assert_eq!(reading.availability, SourceControlAvailability::Available);
        assert_eq!(commands, 0);
        // A non-canonical waypoint spelling never matches the canonical root.
        let mut waypoint = topic_checkout.clone();
        waypoint.root = topic.join("..").join("topic");
        waypoint.id = CheckoutId::from_root(&waypoint.repository, &waypoint.root);
        assert_unavailable_without_git(&waypoint, "waypoint").await;
        // On a case-insensitive filesystem, renaming the checkout in case alone
        // leaves the old spelling reachable on disk yet non-canonical.
        let upper = fixture.root.join("TOPIC");
        let interim = fixture.root.join("topic-rename-interim");
        std::fs::rename(&topic, &interim).unwrap();
        std::fs::rename(&interim, &upper).unwrap();
        let ignores_case = std::fs::metadata(&topic).is_ok();
        if ignores_case {
            assert_unavailable_without_git(&topic_checkout, "case-renamed").await;
        }
        std::fs::rename(&upper, &interim).unwrap();
        std::fs::rename(&interim, &topic).unwrap();
        let (reading, commands) = counting_git(fixture.adapter.observe(&topic_checkout)).await;
        assert_eq!(reading.availability, SourceControlAvailability::Available);
        // Read as unavailable, it is validated again; never read under another
        // name, it still stands validated.
        assert_eq!(commands, usize::from(ignores_case));
        // Replacing the checkout with a symlink onto another Worktree makes the
        // stored path non-canonical too.
        std::fs::remove_dir_all(&topic).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&other, &topic).unwrap();
            assert_unavailable_without_git(&topic_checkout, "symlinked").await;
            std::fs::remove_file(&topic).unwrap();
        }
        // Replacing the checkout at the same canonical path with a different
        // Repository — main or linked — is answered without Git.
        let unrelated = fixture.repository("topic");
        fixture.commit(&unrelated);
        assert_unavailable_without_git(&topic_checkout, "different-main-repo").await;
        std::fs::remove_dir_all(&topic).unwrap();
        let other_worktree = fixture.worktree(&other, "topic", &["-b", "other-topic"]);
        assert_eq!(other_worktree, topic);
        assert_unavailable_without_git(&topic_checkout, "different-linked-worktree").await;
        // Where that other Repository carries an include the disk declines,
        // Git still settles it rather than the disk guessing.
        let other_config = other.join(".git").join("config");
        let saved_config = std::fs::read_to_string(&other_config).unwrap();
        std::fs::write(
            &other_config,
            format!("{saved_config}[include]\n\tpath = elsewhere\n"),
        )
        .unwrap();
        let (reading, commands) = counting_git(fixture.adapter.observe(&topic_checkout)).await;
        assert!(matches!(
            reading.availability,
            SourceControlAvailability::Unavailable { .. }
        ));
        assert!(commands > 0);
        std::fs::write(&other_config, saved_config).unwrap();
        // A stale `.git` file pointing to pruned Worktree metadata costs no Git
        // spawn either.
        std::fs::remove_dir_all(&topic).unwrap();
        std::fs::create_dir(&topic).unwrap();
        std::fs::write(
            topic.join(".git"),
            format!(
                "gitdir: {}\n",
                main.join(".git").join("worktrees").join("pruned").display()
            ),
        )
        .unwrap();
        assert_unavailable_without_git(&topic_checkout, "broken-gitfile").await;
        // Replacing the whole Repository directory with a regular file stops
        // both Worktree listing and checkout observation from spawning Git.
        std::fs::remove_dir_all(&main).unwrap();
        std::fs::write(&main, "").unwrap();
        let (listed, commands) = counting_git(fixture.adapter.list_checkouts(&repository)).await;
        assert!(
            listed
                .as_ref()
                .is_err_and(|error| error.starts_with("Git Worktree listing failed: ")),
            "{listed:?}"
        );
        assert_eq!(commands, 0);
        assert_unavailable_without_git(&main_checkout, "repo-replaced-with-file").await;
    }

    #[tokio::test]
    async fn leaves_worktree_roots_to_git_where_it_reads_them_its_own_way() {
        let fixture = Fixture::new();
        let on_disk = OnDisk::default();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let common = main.join(".git");
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        // Configuration the disk cannot read whole is Git's to judge.
        std::fs::write(
            common.join("config"),
            format!("{config}[include]\n\tpath = elsewhere\n"),
        )
        .unwrap();
        assert_eq!(
            fixture.declined_root(&on_disk, &main, &common).await,
            Some(main.clone())
        );
        assert_eq!(
            fixture.declined_root(&on_disk, &topic, &common).await,
            Some(topic.clone())
        );
        std::fs::write(common.join("config"), &config).unwrap();
        // A Repository configured bare has no main Worktree, though its
        // linked ones keep theirs: the setting is not theirs to read.
        fixture.git(&main, &["config", "core.bare", "true"]);
        assert_eq!(fixture.declined_root(&on_disk, &main, &common).await, None);
        fixture.agreed_root(&on_disk, &topic, &common).await;
        // Unless each Worktree reads configuration of its own, where the
        // shared setting settles it for a Worktree without any.
        fixture.git(&common, &["config", "extensions.worktreeConfig", "true"]);
        assert_eq!(fixture.declined_root(&on_disk, &topic, &common).await, None);
        fixture.git(&common, &["config", "core.bare", "false"]);
        fixture.agreed_root(&on_disk, &main, &common).await;
        fixture.agreed_root(&on_disk, &topic, &common).await;
        // A Worktree's own configuration is read only by Git run in that
        // Worktree, so discovery from another never judged it: whatever it
        // says, of bareness or of anything Git would refuse, is Git's to judge.
        let topic_own = common
            .join("worktrees")
            .join("topic")
            .join("config.worktree");
        let main_own = common.join("config.worktree");
        for (root, own, elsewhere) in [(&topic, &topic_own, &main), (&main, &main_own, &topic)] {
            for (contents, valid) in [
                ("[core]\n\tfilemode = invalid\n", false),
                ("[core]\n\tbare = true\n", false),
                ("[core]\n\tbare = false\n", true),
                ("[core]\n\tfilemode = false\n", true),
            ] {
                std::fs::write(own, contents).unwrap();
                let passed = fixture
                    .adapter
                    .valid_root(elsewhere, &common)
                    .await
                    .expect("Git runs");
                assert_eq!(
                    passed.as_ref(),
                    Some(elsewhere),
                    "Git run elsewhere passes over {}",
                    own.display()
                );
                assert_eq!(
                    fixture.declined_root(&on_disk, root, &common).await,
                    valid.then(|| root.clone()),
                    "{contents:?} in {}",
                    own.display()
                );
            }
            std::fs::remove_file(own).unwrap();
            fixture.agreed_root(&on_disk, root, &common).await;
        }
        std::fs::write(common.join("config"), &config).unwrap();
        // Metadata whose HEAD Git would not recognize is no Worktree's.
        let head = common.join("worktrees").join("topic").join("HEAD");
        let contents = std::fs::read(&head).unwrap();
        std::fs::write(&head, "not a revision\n").unwrap();
        assert_eq!(fixture.declined_root(&on_disk, &topic, &common).await, None);
        std::fs::write(&head, contents).unwrap();
        fixture.agreed_root(&on_disk, &topic, &common).await;
    }

    #[tokio::test]
    async fn discovery_confirms_listed_worktrees_from_disk_and_the_rest_with_git() {
        use crate::{
            protocol::{RepositoryLocation, ResolvedWorkspace, SourceControlAvailability},
            source_control::SourceControl,
        };
        let readings = |resolved: &ResolvedWorkspace| {
            resolved
                .checkouts
                .iter()
                .map(|checkout| {
                    (
                        checkout.association.root.clone(),
                        checkout.availability.clone(),
                        checkout.association.recovery_revision.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let fixture = Fixture::new();
        let main = fixture.repository("main");
        fixture.commit(&main);
        let (_, alone) = counting_git(fixture.adapter.discover(&main)).await;
        let linked = ["a", "b", "c"].map(|name| fixture.worktree(&main, name, &["-b", name]));
        let (resolved, commands) = counting_git(fixture.adapter.discover(&main)).await;
        assert_eq!(commands, alone, "no Git command reads a listed Worktree");
        let read = readings(&resolved);
        assert_eq!(read.len(), 4);
        for (root, availability, recovery) in &read {
            assert_eq!(
                availability,
                &SourceControlAvailability::Available,
                "{}",
                root.display()
            );
            assert!(recovery.is_some(), "{}", root.display());
        }
        // Discovered from a linked Worktree, the main one is established from
        // disk too.
        let (from_linked, commands) = counting_git(fixture.adapter.discover(&linked[0])).await;
        assert_eq!(commands, alone);
        assert_eq!(
            from_linked.workspace.repository.as_ref().unwrap().location,
            RepositoryLocation::Main { root: main.clone() }
        );
        assert_eq!(readings(&from_linked), read);
        // Where the disk cannot confirm them, the Repository's bareness, or its
        // origin remote URL, Git confirms each, to the same effect.
        let config = main.join(".git").join("config");
        let contents = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            format!("{contents}[include]\n\tpath = elsewhere\n"),
        )
        .unwrap();
        let (confirmed, commands) = counting_git(fixture.adapter.discover(&main)).await;
        assert_eq!(readings(&confirmed), read);
        // Each with another before it, since what an included file names may be
        // a program.
        assert_eq!(commands, 2 * (alone + 2 + read.len()));
        // A Worktree whose own configuration Git refuses is unavailable,
        // though discovery from another Worktree never reads it.
        std::fs::write(&config, &contents).unwrap();
        fixture.git(&main, &["config", "extensions.worktreeConfig", "true"]);
        let own = main
            .join(".git")
            .join("worktrees")
            .join("a")
            .join("config.worktree");
        std::fs::write(&own, "[core]\n\tfilemode = invalid\n").unwrap();
        let (refused, commands) = counting_git(fixture.adapter.discover(&main)).await;
        assert_eq!(commands, alone + 1, "Git confirms that Worktree alone");
        for (root, availability, recovery) in readings(&refused) {
            let available = root != linked[0];
            assert_eq!(
                availability == SourceControlAvailability::Available,
                available,
                "{}",
                root.display()
            );
            assert_eq!(recovery.is_some(), available, "{}", root.display());
        }
    }

    #[tokio::test]
    async fn discovery_reads_a_repository_with_one_rev_parse_and_its_listing() {
        use crate::{
            protocol::{
                RepositoryLocation, ResolvedWorkspace, SourceControlAvailability,
                SourceControlCapability,
            },
            source_control::SourceControl,
        };
        let creation = |resolved: &ResolvedWorkspace| {
            let repository = resolved.workspace.repository.as_ref().unwrap();
            (
                repository.location.clone(),
                repository.capabilities.create_checkout.clone(),
            )
        };
        let fixture = Fixture::new();
        let main = fixture.repository("main");
        let (unborn, commands) = counting_git(fixture.adapter.discover(&main)).await;
        assert_eq!(commands, 2);
        assert!(matches!(
            creation(&unborn).1,
            SourceControlCapability::Unsupported { reason } if reason.contains("unborn")
        ));
        fixture.commit(&main);
        let topic = fixture.worktree(&main, "topic", &["-b", "topic"]);
        let inside = topic.join("inside");
        std::fs::create_dir(&inside).unwrap();
        for directory in [&main, &topic, &inside] {
            let (resolved, commands) = counting_git(fixture.adapter.discover(directory)).await;
            assert_eq!(commands, 2, "{}", directory.display());
            assert_eq!(
                creation(&resolved),
                (
                    RepositoryLocation::Main { root: main.clone() },
                    SourceControlCapability::Available
                ),
                "{}",
                directory.display()
            );
        }
        // A bare Repository's bareness is Git's to read at its metadata.
        let bare = fixture.root.join("bare.git");
        fixture.git(
            &fixture.root,
            &[
                "clone",
                "-q",
                "--bare",
                main.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        let from_bare = fixture.worktree(&bare, "from-bare", &["-b", "from-bare"]);
        for directory in [&bare, &from_bare] {
            let (resolved, commands) = counting_git(fixture.adapter.discover(directory)).await;
            assert_eq!(commands, 3, "{}", directory.display());
            assert_eq!(
                creation(&resolved),
                (
                    RepositoryLocation::Bare { root: bare.clone() },
                    SourceControlCapability::Available
                ),
                "{}",
                directory.display()
            );
        }
        // A directory in no Repository, or in one Git cannot read, is told by
        // the one command.
        let plain = fixture.root.join("plain");
        std::fs::create_dir(&plain).unwrap();
        let (resolved, commands) = counting_git(fixture.adapter.discover(&plain)).await;
        assert_eq!(commands, 1);
        assert_eq!(
            resolved.workspace.source_control,
            SourceControlAvailability::NotDetected
        );
        std::fs::write(plain.join(".git"), "gitdir: missing\n").unwrap();
        let (resolved, commands) = counting_git(fixture.adapter.discover(&plain)).await;
        assert_eq!(commands, 1);
        assert!(
            matches!(
                &resolved.workspace.source_control,
                SourceControlAvailability::Unavailable { reason }
                    if reason.starts_with("Git Repository discovery failed: fatal:")
            ),
            "{:?}",
            resolved.workspace.source_control
        );
    }

    #[test]
    fn origin_url_reads_plain_config_and_declines_includes_and_rewrites() {
        use super::OriginUrl;

        let dir = tempfile::tempdir().unwrap();
        let on_disk = OnDisk::default();
        let write = |text: &str| std::fs::write(dir.path().join("config"), text).unwrap();

        write("[core]\n\trepositoryformatversion = 0\n\tbare = false\n");
        assert_eq!(on_disk.origin_url(dir.path()), OriginUrl::Absent);

        write(
            "[remote \"origin\"]\n\turl = https://github.com/org/atlas.git\n\turl = https://mirror.example.com/atlas.git\n",
        );
        assert_eq!(
            on_disk.origin_url(dir.path()),
            OriginUrl::Found("https://github.com/org/atlas.git".to_owned()),
            "takes the first origin url, matching git remote get-url origin"
        );

        write("[remote \"origin\"]\n\turl = https://octocat:ghp_secret@github.com/org/atlas.git\n");
        assert_eq!(
            on_disk.origin_url(dir.path()),
            OriginUrl::Found("https://***@github.com/org/atlas.git".to_owned()),
            "redacts embedded credentials"
        );

        write("[remote \"upstream\"]\n\turl = https://github.com/other/atlas.git\n");
        assert_eq!(on_disk.origin_url(dir.path()), OriginUrl::Absent);

        write(
            "[include]\n\tpath = extra.gitconfig\n[remote \"origin\"]\n\turl = https://github.com/org/atlas.git\n",
        );
        assert_eq!(
            on_disk.origin_url(dir.path()),
            OriginUrl::Declined,
            "declines configs with includes so Git resolves them"
        );

        write(
            "[url \"ssh://git@github.com/\"]\n\tinsteadOf = https://github.com/\n[remote \"origin\"]\n\turl = https://github.com/org/atlas.git\n",
        );
        assert_eq!(
            on_disk.origin_url(dir.path()),
            OriginUrl::Declined,
            "declines configs with url rewrites so Git resolves insteadOf"
        );
    }

    #[test]
    fn packed_branches_cache_bounds_entries_lru_and_drops_removed_files() {
        let cap = super::MAX_PACKED_REFS_CACHES;
        let dir = tempfile::tempdir().unwrap();
        let on_disk = OnDisk::default();
        let format = super::Format {
            id_length: 40,
            bare: Some(false),
            worktree_config: false,
        };
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let content = format!("{commit} refs/heads/main\n");

        let mut commons = Vec::new();
        for index in 0..(cap + 2) {
            let common = dir.path().join(format!("repo-{index}"));
            std::fs::create_dir(&common).unwrap();
            std::fs::write(common.join("packed-refs"), &content).unwrap();
            commons.push(common);
        }

        // Fill the cache to its cap.
        for common in &commons[..cap] {
            let branches = on_disk.packed_branches(common, &format).unwrap();
            assert_eq!(
                branches.get("refs/heads/main").map(String::as_str),
                Some(commit)
            );
        }
        assert_eq!(on_disk.packed_cache_len(), cap);

        // Touch entry 0 so entry 1 becomes least recently used, then read entry `cap`.
        assert!(on_disk.packed_branches(&commons[0], &format).is_some());
        assert!(on_disk.packed_branches(&commons[cap], &format).is_some());
        assert_eq!(
            on_disk.packed_cache_len(),
            cap,
            "packed-refs cache must stay bounded at MAX_PACKED_REFS_CACHES entries"
        );
        assert!(
            on_disk.packed_cache_contains(&commons[0]),
            "recently used entry 0 must stay cached"
        );
        assert!(
            !on_disk.packed_cache_contains(&commons[1]),
            "least recently used entry 1 must be evicted"
        );
        assert!(on_disk.packed_cache_contains(&commons[cap]));

        // Removing a repository's packed-refs file removes its cached entry on
        // the next read instead of leaking it indefinitely.
        std::fs::remove_file(commons[0].join("packed-refs")).unwrap();
        let gone = on_disk.packed_branches(&commons[0], &format).unwrap();
        assert!(gone.is_empty());
        assert!(
            !on_disk.packed_cache_contains(&commons[0]),
            "removed packed-refs file must drop its cached entry"
        );
        assert_eq!(on_disk.packed_cache_len(), cap - 1);
    }
}
