//! What an apply does to the install and the Session database, through one narrow seam (ADR-0100): every rename,
//! link, copy, removal and probe an apply makes of them is asked of an [`ApplyFs`], so a test stands in a disk that
//! fails as Windows Defender, a second disk, a full disk or macOS's App Management make real ones fail, on every
//! platform, and its journal is written through it too, so a journal that cannot be written is met before anything
//! it journals. What else an apply writes for itself — its log, a link it repairs on macOS — goes to the disk
//! directly.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::os;
use crate::updater::Platform;

/// The disk as an apply sees it.
pub(crate) trait ApplyFs: Send + Sync {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Exchanges what stands at `a` and at `b` in one step; [`io::ErrorKind::Unsupported`] where the disk or the
    /// platform cannot.
    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()>;
    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()>;
    /// Copies the file, folder or link at `from` to `to`, which must not exist, keeping links as links and each
    /// file's permissions.
    fn copy_tree(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Copies the file at `from` over `to`, answering how many bytes it copied.
    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<u64>;
    /// Removes the file, link or folder at `path`, all of it; nothing standing there is no failure.
    fn remove(&self, path: &Path) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    /// Removes the folder at `path` where it is empty, and leaves it where it is not.
    fn remove_empty_dir(&self, path: &Path);
    /// How many bytes this user may still write on the disk holding `directory`.
    fn available_space(&self, directory: &Path) -> io::Result<u64>;
    /// Makes and removes a file in `directory`, failing as writing there would.
    fn probe_write(&self, directory: &Path) -> io::Result<()>;
    fn exists(&self, path: &Path) -> bool;
    /// Whether `a` and `b` are links to one file: a `.prev` an apply linked aside, before the new file replaced it.
    fn same_file(&self, a: &Path, b: &Path) -> bool;
    /// The time by the clock a retry is held to.
    fn now(&self) -> Instant;
    /// Waits `moment`, as a retry does between its attempts.
    fn pause(&self, moment: Duration);
    /// Replaces the file at `path` whole with `bytes`, readable by this user alone: the apply's journal. Tried once,
    /// waiting for nobody to let go of it.
    fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
}

/// The disk as the OS gives it.
pub(crate) struct OsFs;

impl ApplyFs for OsFs {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()> {
        os::exchange(a, b)
    }

    fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
        std::fs::hard_link(original, link)
    }

    fn copy_tree(&self, from: &Path, to: &Path) -> io::Result<()> {
        copy_tree(from, to)
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<u64> {
        std::fs::copy(from, to)
    }

    fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        crate::runtime::replace_private_file_at_once(path, bytes)
            .map_err(|error| in_its_words(&error))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let removed = match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
            Ok(_) => std::fs::remove_file(path),
            Err(error) => Err(error),
        };
        match removed {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path)
    }

    fn remove_empty_dir(&self, path: &Path) {
        let _ = std::fs::remove_dir(path);
    }

    fn available_space(&self, directory: &Path) -> io::Result<u64> {
        os::available_space(directory)
    }

    fn probe_write(&self, directory: &Path) -> io::Result<()> {
        let probe = directory.join(format!(
            ".shaman-update-probe-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)?;
        std::fs::remove_file(&probe)
    }

    fn exists(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok()
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
                (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
                _ => false,
            }
        }
        #[cfg(windows)]
        {
            matches!((os::file_id(a), os::file_id(b)), (Ok(a), Ok(b)) if a == b)
        }
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn pause(&self, moment: Duration) {
        std::thread::sleep(moment);
    }
}

/// An error in its own words, its file among them, beside the OS's code for it, which an [`io::Error`] holds either or.
#[derive(Debug)]
struct Said {
    words: String,
    code: Option<i32>,
}

impl std::fmt::Display for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words)
    }
}

impl std::error::Error for Said {}

/// `error` with all it says and the OS's code for it, where the OS gave one, so a file held for a moment is known for
/// one ([`held_for_a_moment`]).
pub(crate) fn in_its_words(error: &anyhow::Error) -> io::Error {
    let of_os = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>());
    io::Error::new(
        of_os.map_or(io::ErrorKind::Other, io::Error::kind),
        Said {
            words: format!("{error:#}"),
            code: of_os.and_then(io::Error::raw_os_error),
        },
    )
}

/// The OS's code for `error`, where it gave one.
fn os_code(error: &io::Error) -> Option<i32> {
    error
        .raw_os_error()
        .or_else(|| error.get_ref()?.downcast_ref::<Said>()?.code)
}

/// Copies `from` to `to` as [`ApplyFs::copy_tree`] does.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(from)?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(from)?;
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, to);
        #[cfg(windows)]
        return if std::fs::metadata(from).is_ok_and(|followed| followed.is_dir()) {
            std::os::windows::fs::symlink_dir(target, to)
        } else {
            std::os::windows::fs::symlink_file(target, to)
        };
    }
    if metadata.is_dir() {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        std::fs::set_permissions(to, metadata.permissions())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

/// How long Windows is given, in all, to let go of a file it holds open while it scans it, and how the waits between
/// attempts grow.
pub(crate) const RETRY_FOR: Duration = Duration::from_secs(5);
const FIRST_PAUSE: Duration = Duration::from_millis(50);
const LONGEST_PAUSE: Duration = Duration::from_millis(300);

/// Whether `error` is Windows holding a file open for a moment, as an antivirus scan of a file just written does:
/// a sharing or lock violation, or access denied.
pub(crate) fn held_for_a_moment(error: &io::Error, platform: Platform) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    platform == Platform::Windows
        && matches!(
            os_code(error),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
}

/// Does `attempt` until it succeeds, retrying while it fails as a file held for a moment does on `platform`, the pause
/// between attempts growing from 50 ms to 300 ms. None is begun once [`RETRY_FOR`] has gone by on the clock, however
/// much of it the attempts themselves took, so `attempt` is to wait for nothing of its own.
pub(crate) fn retrying<T>(
    fs: &dyn ApplyFs,
    platform: Platform,
    mut attempt: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let until = fs.now() + RETRY_FOR;
    let mut pause = FIRST_PAUSE;
    loop {
        let attempted = attempt();
        let left = until.saturating_duration_since(fs.now());
        match attempted {
            Err(error) if held_for_a_moment(&error, platform) && !left.is_zero() => {
                let pause_now = pause.min(left);
                tracing::debug!("a file is held for now, trying again in {pause_now:?}: {error}");
                fs.pause(pause_now);
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
            done => return done,
        }
    }
}

/// A hidden sibling of `path`, named for what it holds: `.<name>.<role>.<id>`.
pub(crate) fn sibling(path: &Path, role: &str, id: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{role}.{id}"))
}

#[cfg(any(test, shaman_updater_test_override))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod faults {
    //! A disk that fails as a test asks it to: in unit tests, and in the apply helper of a build carrying the updater's
    //! test override, whose real-binary tests name the faults it is to meet.

    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    use super::*;

    /// One operation of an [`ApplyFs`], as a fault names the one it fails.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Op {
        Rename,
        Exchange,
        HardLink,
        CopyTree,
        CopyFile,
        Remove,
        CreateDir,
        ProbeWrite,
        WriteFile,
    }

    /// A fault: the operation it fails, what it fails with, and the path whose name it fails on, where it fails only
    /// one.
    pub(crate) struct Fault {
        op: Op,
        only_to: Option<String>,
        error: Box<dyn Fn() -> io::Error + Send + Sync>,
        times: usize,
        /// How many operations it would fail it lets pass first.
        skip: usize,
        /// How long each it fails takes to.
        takes: Duration,
    }

    impl Fault {
        /// Fails `op` once with `error`.
        pub(crate) fn on(op: Op, error: impl Fn() -> io::Error + Send + Sync + 'static) -> Self {
            Self {
                op,
                only_to: None,
                error: Box::new(error),
                times: 1,
                skip: 0,
                takes: Duration::ZERO,
            }
        }

        /// Lets the first `skip` operations it would fail pass.
        pub(crate) fn after(mut self, skip: usize) -> Self {
            self.skip = skip;
            self
        }

        /// Fails only an operation whose destination's name contains `name`.
        pub(crate) fn to(mut self, name: &str) -> Self {
            self.only_to = Some(name.to_owned());
            self
        }

        /// Has each operation it fails take `takes` to fail, by the clock its disk tells.
        pub(crate) fn taking(mut self, takes: Duration) -> Self {
            self.takes = takes;
            self
        }

        pub(crate) fn times(mut self, times: usize) -> Self {
            self.times = times;
            self
        }

        pub(crate) fn always(self) -> Self {
            self.times(usize::MAX)
        }
    }

    /// The real disk, but for the faults it was given and the space it is told it has; every operation recorded,
    /// and no pause waited out: its clock is moved on by each instead, and by whatever a fault takes.
    #[derive(Clone)]
    pub(crate) struct FaultyFs {
        began: Instant,
        pub(crate) elapsed: Arc<Mutex<Duration>>,
        faults: Arc<Mutex<VecDeque<Fault>>>,
        /// The change, counted from 0, at which the process is taken to die: it panics before making it, leaving the
        /// disk as a kill would.
        crash_at: Arc<Mutex<Option<usize>>>,
        changes: Arc<Mutex<usize>>,
        space: Arc<Mutex<Option<u64>>>,
        pub(crate) log: Arc<Mutex<Vec<String>>>,
        pub(crate) pauses: Arc<Mutex<Vec<Duration>>>,
    }

    impl FaultyFs {
        pub(crate) fn new() -> Self {
            Self {
                began: Instant::now(),
                elapsed: Arc::default(),
                faults: Arc::default(),
                crash_at: Arc::default(),
                changes: Arc::default(),
                space: Arc::default(),
                log: Arc::default(),
                pauses: Arc::default(),
            }
        }

        pub(crate) fn failing(self, fault: Fault) -> Self {
            self.faults.lock().unwrap().push_back(fault);
            self
        }

        /// Dies before making the `change`-th change, counted from 0.
        pub(crate) fn crashing_at(self, change: usize) -> Self {
            *self.crash_at.lock().unwrap() = Some(change);
            self
        }

        pub(crate) fn with_space(self, bytes: u64) -> Self {
            *self.space.lock().unwrap() = Some(bytes);
            self
        }

        #[cfg(test)]
        pub(crate) fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        /// The disk the test override's `apply_faults` name, each failing every time: `snapshot_copy`, the Session
        /// database's copy failing as a full disk does; `swap_refused`, every rename into the install refused as
        /// macOS's App Management refuses one.
        #[cfg(shaman_updater_test_override)]
        pub(crate) fn named(names: &[String]) -> Self {
            let mut fs = Self::new();
            for name in names {
                fs = match name.as_str() {
                    "snapshot_copy" => fs.failing(
                        Fault::on(Op::CopyFile, || io::Error::from(io::ErrorKind::StorageFull))
                            .to("backup")
                            .always(),
                    ),
                    "swap_refused" => fs
                        .failing(
                            Fault::on(Op::Exchange, || io::Error::from_raw_os_error(1)).always(),
                        )
                        .failing(
                            Fault::on(Op::HardLink, || io::Error::from_raw_os_error(1)).always(),
                        )
                        .failing(
                            Fault::on(Op::Rename, || io::Error::from_raw_os_error(1))
                                .to(".old.")
                                .always(),
                        ),
                    other => {
                        tracing::warn!("the test override names no apply fault {other:?}");
                        fs
                    }
                };
            }
            fs
        }

        fn check(&self, op: Op, to: &Path) -> io::Result<()> {
            if op != Op::ProbeWrite {
                let mut changes = self.changes.lock().unwrap();
                let change = *changes;
                *changes += 1;
                if *self.crash_at.lock().unwrap() == Some(change) {
                    panic!("killed before change {change}: {op:?} {}", to.display());
                }
            }
            self.log.lock().unwrap().push(format!(
                "{op:?} {}",
                to.file_name().unwrap_or_default().to_string_lossy()
            ));
            let mut faults = self.faults.lock().unwrap();
            let found = faults.iter_mut().position(|fault| {
                fault.op == op
                    && fault.times > 0
                    && fault
                        .only_to
                        .as_deref()
                        .is_none_or(|name| to.to_string_lossy().contains(name))
            });
            let Some(index) = found else {
                return Ok(());
            };
            let fault = &mut faults[index];
            if fault.skip > 0 {
                fault.skip -= 1;
                return Ok(());
            }
            fault.times = fault.times.saturating_sub(1);
            *self.elapsed.lock().unwrap() += fault.takes;
            let error = (fault.error)();
            if fault.times == 0 {
                faults.remove(index);
            }
            Err(error)
        }
    }

    impl ApplyFs for FaultyFs {
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.check(Op::Rename, to)?;
            OsFs.rename(from, to)
        }

        fn exchange(&self, a: &Path, b: &Path) -> io::Result<()> {
            self.check(Op::Exchange, b)?;
            OsFs.exchange(a, b)
        }

        fn hard_link(&self, original: &Path, link: &Path) -> io::Result<()> {
            self.check(Op::HardLink, link)?;
            OsFs.hard_link(original, link)
        }

        fn copy_tree(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.check(Op::CopyTree, to)?;
            OsFs.copy_tree(from, to)
        }

        fn copy_file(&self, from: &Path, to: &Path) -> io::Result<u64> {
            self.check(Op::CopyFile, to)?;
            OsFs.copy_file(from, to)
        }

        fn remove(&self, path: &Path) -> io::Result<()> {
            self.check(Op::Remove, path)?;
            OsFs.remove(path)
        }

        fn create_dir_all(&self, path: &Path) -> io::Result<()> {
            self.check(Op::CreateDir, path)?;
            OsFs.create_dir_all(path)
        }

        fn remove_empty_dir(&self, path: &Path) {
            OsFs.remove_empty_dir(path);
        }

        fn available_space(&self, directory: &Path) -> io::Result<u64> {
            match *self.space.lock().unwrap() {
                Some(bytes) => Ok(bytes),
                None => OsFs.available_space(directory),
            }
        }

        fn probe_write(&self, directory: &Path) -> io::Result<()> {
            self.check(Op::ProbeWrite, directory)?;
            OsFs.probe_write(directory)
        }

        fn exists(&self, path: &Path) -> bool {
            OsFs.exists(path)
        }

        fn same_file(&self, a: &Path, b: &Path) -> bool {
            OsFs.same_file(a, b)
        }

        fn pause(&self, moment: Duration) {
            *self.elapsed.lock().unwrap() += moment;
            self.pauses.lock().unwrap().push(moment);
        }

        fn now(&self) -> Instant {
            self.began + *self.elapsed.lock().unwrap()
        }

        fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
            self.check(Op::WriteFile, path)?;
            OsFs.write_private(path, bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        faults::{Fault, FaultyFs, Op},
        *,
    };

    fn sharing_violation() -> io::Error {
        io::Error::from_raw_os_error(32)
    }

    /// On every platform, since a recovery tells by it which version an installed file is.
    #[test]
    fn a_file_is_the_same_wherever_it_is_linked_and_no_other_is_however_alike() {
        let directory = tempfile::tempdir().unwrap();
        let [file, link, copy, missing] =
            ["file", "link", "copy", "missing"].map(|name| directory.path().join(name));
        std::fs::write(&file, "one").unwrap();
        OsFs.hard_link(&file, &link).unwrap();
        std::fs::copy(&file, &copy).unwrap();
        assert!(OsFs.same_file(&file, &link));
        assert!(OsFs.same_file(&link, &file));
        assert!(!OsFs.same_file(&file, &copy));
        assert!(!OsFs.same_file(&file, &missing));
        assert!(!OsFs.same_file(&missing, &missing));
    }

    #[test]
    fn a_file_windows_holds_for_a_moment_is_tried_again_with_growing_pauses() {
        let fs = FaultyFs::new().failing(Fault::on(Op::Rename, sharing_violation).times(4));
        let directory = tempfile::tempdir().unwrap();
        let (from, to) = (directory.path().join("a"), directory.path().join("b"));
        std::fs::write(&from, b"a").unwrap();
        retrying(&fs, Platform::Windows, || fs.rename(&from, &to)).unwrap();
        assert!(to.is_file());
        let millis: Vec<_> = fs
            .pauses
            .lock()
            .unwrap()
            .iter()
            .map(Duration::as_millis)
            .collect();
        assert_eq!(millis, [50, 100, 200, 300]);
    }

    #[test]
    fn access_denied_is_retried_too_until_five_seconds_have_gone() {
        let fs = FaultyFs::new()
            .failing(Fault::on(Op::Rename, || io::Error::from_raw_os_error(5)).always());
        let directory = tempfile::tempdir().unwrap();
        let (from, to) = (directory.path().join("a"), directory.path().join("b"));
        std::fs::write(&from, b"a").unwrap();
        let error = retrying(&fs, Platform::Windows, || fs.rename(&from, &to)).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
        assert_eq!(*fs.elapsed.lock().unwrap(), RETRY_FOR);
    }

    /// The time attempts take is time gone by, whatever is waited between them.
    #[test]
    fn what_each_attempt_takes_counts_against_the_five_seconds() {
        for takes in [Duration::from_millis(500), Duration::from_secs(4)] {
            let fs = FaultyFs::new().failing(
                Fault::on(Op::Rename, sharing_violation)
                    .always()
                    .taking(takes),
            );
            let directory = tempfile::tempdir().unwrap();
            let (from, to) = (directory.path().join("a"), directory.path().join("b"));
            std::fs::write(&from, b"a").unwrap();
            retrying(&fs, Platform::Windows, || fs.rename(&from, &to)).unwrap_err();
            let elapsed = *fs.elapsed.lock().unwrap();
            assert!(
                elapsed >= RETRY_FOR && elapsed <= RETRY_FOR + takes,
                "{elapsed:?} with each taking {takes:?}"
            );
        }
    }

    #[test]
    fn an_error_names_its_file_and_is_known_by_the_code_the_os_gave_it() {
        let held = anyhow::Error::from(sharing_violation()).context("replace \"journal.json\"");
        let held = in_its_words(&held);
        assert!(
            held.to_string().starts_with("replace \"journal.json\": "),
            "{held}"
        );
        assert!(held_for_a_moment(&held, Platform::Windows));
        let refused = anyhow::Error::from(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "it is read-only",
        ));
        let refused = in_its_words(&refused.context("replace \"journal.json\""));
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        assert!(!held_for_a_moment(&refused, Platform::Windows));
    }

    #[test]
    fn only_windows_is_given_a_moment() {
        let fs = FaultyFs::new().failing(Fault::on(Op::Rename, sharing_violation));
        let directory = tempfile::tempdir().unwrap();
        let (from, to) = (directory.path().join("a"), directory.path().join("b"));
        std::fs::write(&from, b"a").unwrap();
        assert!(retrying(&fs, Platform::Linux, || fs.rename(&from, &to)).is_err());
        assert!(fs.pauses.lock().unwrap().is_empty());
    }

    #[test]
    fn a_tree_is_copied_with_its_links_and_permissions() {
        let directory = tempfile::tempdir().unwrap();
        let from = directory.path().join("Shaman.app");
        std::fs::create_dir_all(from.join("Contents/MacOS")).unwrap();
        std::fs::write(from.join("Contents/MacOS/shaman-desktop"), b"app").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                from.join("Contents/MacOS/shaman-desktop"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
            std::os::unix::fs::symlink("MacOS", from.join("Contents/Current")).unwrap();
        }
        let to = directory.path().join("copy");
        OsFs.copy_tree(&from, &to).unwrap();
        assert_eq!(
            std::fs::read(to.join("Contents/MacOS/shaman-desktop")).unwrap(),
            b"app"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(to.join("Contents/MacOS/shaman-desktop"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
            assert_eq!(
                std::fs::read_link(to.join("Contents/Current")).unwrap(),
                Path::new("MacOS")
            );
        }
    }

    #[test]
    fn a_sibling_is_hidden_and_named_for_its_role() {
        let path = Path::new("install").join("shaman.exe");
        assert_eq!(
            sibling(&path, "new", "ab12"),
            Path::new("install").join(".shaman.exe.new.ab12")
        );
    }
}
