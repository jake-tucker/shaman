//! Putting a staged update in place of the install, and back again (ADR-0100), on every platform without
//! elevation:
//!
//! - **macOS desktop app:** the new `Shaman.app` is staged beside the installed one and exchanged with it in one step
//!   (`renamex_np(RENAME_SWAP)`), falling back to two renames on a volume that cannot exchange.
//! - **macOS and Linux:** each new file is staged beside the one it replaces, the installed one is linked aside as
//!   `.prev`, and the new one renamed over it, so the installed path always holds one or the other; on a Linux desktop
//!   install `shaman` and `shaman-desktop` are swapped in lockstep, the first put back at once where the second fails.
//! - **Windows:** a running executable cannot be replaced but can be renamed, so each installed file is renamed aside
//!   as `.old` (no `.exe`, so it never matches on `PATH`) before its replacement is renamed in, each rename tried
//!   again for as long as an antivirus scan holds the file.
//!
//! Every step is asked of an [`ApplyFs`], and every staged or set-aside path is hidden beside the install, on its
//! disk, so each swap is a rename.

use std::{
    io,
    path::{Path, PathBuf},
};

use super::fs::{ApplyFs, retrying, sibling};
use crate::{protocol::update::InstallKind, updater::Platform};

/// How a plan puts each file in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Style {
    /// Link the installed file aside, then rename the new one over it.
    Replace,
    /// Rename the installed file aside, then rename the new one in.
    Aside,
    /// Exchange the installed bundle and the new one in one step.
    Exchange,
}

/// One file or bundle an update replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwapItem {
    /// What is installed, and replaced.
    pub(crate) target: PathBuf,
    /// The replacement, as staging unpacked it.
    pub(crate) source: PathBuf,
    /// Where the replacement waits beside the install.
    pub(crate) staged: PathBuf,
    /// Where what was installed is set aside.
    pub(crate) backup: PathBuf,
}

/// Why an apply could not go on, as its reader is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyFailure(pub(crate) String);

impl std::fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What macOS says where App Management keeps this process from changing an app it did not install.
const EPERM: i32 = 1;

/// The plan of one update's swap: what it replaces, and how, on one platform.
#[derive(Clone, Debug)]
pub(crate) struct SwapPlan {
    platform: Platform,
    kind: InstallKind,
    style: Style,
    pub(crate) items: Vec<SwapItem>,
}

/// The replacements staged beside the install, and which of them were moved there rather than copied, so moving
/// them back leaves the staged update as it was.
#[derive(Debug)]
pub(crate) struct Staged {
    moved: Vec<bool>,
}

/// What a swap did: which items it replaced, each with what it set aside.
#[derive(Debug)]
pub(crate) struct Swapped {
    /// For each item swapped, whether something was installed there to set aside.
    replaced: Vec<bool>,
}

impl SwapPlan {
    /// The plan for an install of `kind` at `install_path` on `platform`, replaced by what was staged at
    /// `payload_root` — the unpacked app bundle or folder — with the `shaman` in it at `staged_shaman`, its siblings
    /// named for `id`.
    pub(crate) fn for_install(
        kind: InstallKind,
        install_path: &Path,
        payload_root: &Path,
        staged_shaman: &Path,
        platform: Platform,
        id: &str,
    ) -> Self {
        let style = match (kind, platform) {
            (InstallKind::Desktop, Platform::MacOs) => Style::Exchange,
            (_, Platform::Windows) => Style::Aside,
            _ => Style::Replace,
        };
        let item = |target: PathBuf, source: PathBuf| {
            let name = target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let backup = match style {
                // `.shaman.old.<id>`, never `.shaman.exe.old.<id>`, so a backup never matches on `PATH`.
                Style::Aside => target.with_file_name(format!(
                    ".{}.old.{id}",
                    Path::new(&name)
                        .file_stem()
                        .map(|stem| stem.to_string_lossy().into_owned())
                        .unwrap_or(name.clone())
                )),
                Style::Replace | Style::Exchange => sibling(&target, "prev", id),
            };
            SwapItem {
                staged: sibling(&target, "new", id),
                backup,
                target,
                source,
            }
        };
        let items = match (kind, platform) {
            (InstallKind::Bare, _) => {
                vec![item(
                    install_path.to_path_buf(),
                    staged_shaman.to_path_buf(),
                )]
            }
            (InstallKind::Desktop, Platform::MacOs) => {
                vec![item(install_path.to_path_buf(), payload_root.to_path_buf())]
            }
            (InstallKind::Desktop, Platform::Linux) => ["shaman", "shaman-desktop"]
                .into_iter()
                .map(|name| item(install_path.join(name), payload_root.join(name)))
                .collect(),
            (InstallKind::Desktop, Platform::Windows) => {
                ["shaman.exe", "shaman-desktop.exe", "app-icon-256.png"]
                    .into_iter()
                    .map(|name| item(install_path.join(name), payload_root.join(name)))
                    .collect()
            }
        };
        Self {
            platform,
            kind,
            style,
            items,
        }
    }

    /// Every path this plan stages or sets aside beside the install, which a helper that never finished leaves behind.
    pub(crate) fn sibling_paths(&self) -> Vec<PathBuf> {
        self.items
            .iter()
            .flat_map(|item| [item.staged.clone(), item.backup.clone()])
            .collect()
    }

    /// The directories the plan writes in.
    fn directories(&self) -> Vec<PathBuf> {
        let mut directories: Vec<PathBuf> = self
            .items
            .iter()
            .filter_map(|item| item.target.parent().map(Path::to_path_buf))
            .collect();
        directories.dedup();
        directories
    }

    /// Stages each replacement beside the install while the running Server still serves: checks the install's
    /// directory may be written and holds `room_needed` bytes besides, then moves each replacement there, or copies
    /// it where it is on another disk. A replacement the staged update does not carry — an icon an older release
    /// lacked, say — is left as installed. On any failure what was staged is taken back, and nothing installed was
    /// touched.
    pub(crate) fn stage(&self, fs: &dyn ApplyFs, room_needed: u64) -> Result<Staged, ApplyFailure> {
        for directory in self.directories() {
            fs.probe_write(&directory)
                .map_err(|error| self.failure("could not write beside the install", &error))?;
            let room = fs.available_space(&directory).map_err(|error| {
                self.failure(
                    "could not tell how much room the install's disk has",
                    &error,
                )
            })?;
            if room < room_needed {
                return Err(ApplyFailure(format!(
                    "the update needs {} MB free beside the install at {}, and only {} MB is",
                    room_needed.div_ceil(1_000_000),
                    directory.display(),
                    room / 1_000_000
                )));
            }
        }
        let mut moved = Vec::new();
        for item in &self.items {
            if !fs.exists(&item.source) {
                moved.push(false);
                continue;
            }
            // Something left at the staged path by a helper that never finished is in the way.
            let _ = fs.remove(&item.staged);
            let placed = match fs.rename(&item.source, &item.staged) {
                Ok(()) => Ok(true),
                Err(error) if crosses_devices(&error) => fs
                    .copy_tree(&item.source, &item.staged)
                    .map(|()| false)
                    .inspect_err(|_| {
                        let _ = fs.remove(&item.staged);
                    }),
                Err(error) => Err(error),
            };
            match placed {
                Ok(was_moved) => moved.push(was_moved),
                Err(error) => {
                    self.unstage(fs, &Staged { moved });
                    return Err(
                        self.failure("could not stage the update beside the install", &error)
                    );
                }
            }
        }
        Ok(Staged { moved })
    }

    /// Takes back what [`Self::stage`] staged: what it moved, moved back where staging unpacked it, and what it
    /// copied, removed.
    pub(crate) fn unstage(&self, fs: &dyn ApplyFs, staged: &Staged) {
        for (item, moved) in self.items.iter().zip(&staged.moved) {
            if !fs.exists(&item.staged) {
                continue;
            }
            let taken_back = if *moved {
                fs.rename(&item.staged, &item.source)
            } else {
                fs.remove(&item.staged)
            };
            if let Err(error) = taken_back {
                tracing::warn!(
                    "could not take back the update staged at {}: {error}",
                    item.staged.display()
                );
                let _ = fs.remove(&item.staged);
            }
        }
    }

    /// Puts every staged replacement in place, setting each installed one aside. Where any fails, those already
    /// swapped are put back at once and the failure answered, leaving the install as it was.
    pub(crate) fn swap(&self, fs: &dyn ApplyFs) -> Result<Swapped, ApplyFailure> {
        let mut swapped = Swapped {
            replaced: Vec::new(),
        };
        for item in &self.items {
            if !fs.exists(&item.staged) {
                // Not carried by the update: left as installed, and nothing to put back.
                swapped.replaced.push(false);
                continue;
            }
            match self.swap_one(fs, item) {
                Ok(()) => swapped.replaced.push(true),
                Err(error) => {
                    let failure = self.failure(
                        &format!("could not replace {}", item.target.display()),
                        &error,
                    );
                    if let Err(reversal) = self.reverse(fs, &swapped) {
                        return Err(ApplyFailure(format!("{failure}; {reversal}")));
                    }
                    return Err(failure);
                }
            }
        }
        Ok(swapped)
    }

    fn swap_one(&self, fs: &dyn ApplyFs, item: &SwapItem) -> io::Result<()> {
        let installed = fs.exists(&item.target);
        match self.style {
            Style::Replace => {
                if installed {
                    let _ = fs.remove(&item.backup);
                    fs.hard_link(&item.target, &item.backup)?;
                }
                fs.rename(&item.staged, &item.target).inspect_err(|_| {
                    let _ = fs.remove(&item.backup);
                })
            }
            Style::Aside => {
                let retried =
                    |attempt: &dyn Fn() -> io::Result<()>| retrying(fs, self.platform, attempt);
                if installed {
                    retried(&|| fs.rename(&item.target, &item.backup))?;
                }
                retried(&|| fs.rename(&item.staged, &item.target)).inspect_err(|_| {
                    if installed {
                        let _ = retried(&|| fs.rename(&item.backup, &item.target));
                    }
                })
            }
            Style::Exchange => match fs.exchange(&item.staged, &item.target) {
                Ok(()) => fs.rename(&item.staged, &item.backup).inspect_err(|_| {
                    // The old bundle is where the new one waited; put it back rather than leave it unnamed.
                    let _ = fs.exchange(&item.staged, &item.target);
                }),
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    if installed {
                        fs.rename(&item.target, &item.backup)?;
                    }
                    fs.rename(&item.staged, &item.target).inspect_err(|_| {
                        if installed {
                            let _ = fs.rename(&item.backup, &item.target);
                        }
                    })
                }
                Err(error) => Err(error),
            },
        }
    }

    /// Puts back what `swapped` replaced, so the install is as it was before the swap; the replacements are removed,
    /// or on Windows set aside where they cannot be.
    pub(crate) fn reverse(&self, fs: &dyn ApplyFs, swapped: &Swapped) -> Result<(), ApplyFailure> {
        let mut failures = Vec::new();
        for (item, replaced) in self.items.iter().zip(&swapped.replaced).rev() {
            if let Err(error) = self.reverse_one(fs, item, *replaced) {
                failures.push(format!(
                    "could not put back {}: {error}",
                    item.target.display()
                ));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(ApplyFailure(failures.join("; ")))
        }
    }

    fn reverse_one(&self, fs: &dyn ApplyFs, item: &SwapItem, replaced: bool) -> io::Result<()> {
        let had_backup = fs.exists(&item.backup);
        if !replaced {
            return Ok(());
        }
        match self.style {
            Style::Replace if had_backup => fs.rename(&item.backup, &item.target),
            Style::Replace => fs.remove(&item.target),
            Style::Aside => {
                // The replacement may still be held for a moment; set it aside under a name the startup sweep knows.
                let failed = PathBuf::from(format!("{}.failed", item.backup.display()));
                if fs.exists(&item.target) {
                    retrying(fs, self.platform, || fs.rename(&item.target, &failed))?;
                    let _ = fs.remove(&failed);
                }
                if had_backup {
                    retrying(fs, self.platform, || fs.rename(&item.backup, &item.target))?;
                }
                Ok(())
            }
            Style::Exchange if had_backup => match fs.exchange(&item.backup, &item.target) {
                Ok(()) => fs.remove(&item.backup),
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    let failed = sibling(&item.target, "failed", "update");
                    let _ = fs.remove(&failed);
                    fs.rename(&item.target, &failed)?;
                    fs.rename(&item.backup, &item.target)?;
                    fs.remove(&failed)
                }
                Err(error) => Err(error),
            },
            Style::Exchange => fs.remove(&item.target),
        }
    }

    /// Lets go of what the swap set aside, once the update is committed. What cannot be removed yet — an executable
    /// Windows still runs, for a TUI or a Keeper still open on it — is left for a later start's sweep, and answered.
    pub(crate) fn commit(&self, fs: &dyn ApplyFs) -> Vec<PathBuf> {
        let mut left = Vec::new();
        for item in &self.items {
            if let Err(error) = fs.remove(&item.backup) {
                tracing::info!(
                    "left {} for a later start to remove: {error}",
                    item.backup.display()
                );
                left.push(item.backup.clone());
            }
            let _ = fs.remove(&item.staged);
        }
        left
    }

    /// `error`, met while `doing`, as its reader is told: where macOS's App Management kept this process from
    /// changing the desktop app, how to update it instead.
    fn failure(&self, doing: &str, error: &io::Error) -> ApplyFailure {
        if self.platform == Platform::MacOs
            && self.kind == InstallKind::Desktop
            && error.raw_os_error() == Some(EPERM)
        {
            return ApplyFailure(crate::updater::install::APP_MANAGEMENT_BLOCKED.to_owned());
        }
        ApplyFailure(format!("{doing}: {error}"))
    }
}

/// Whether `error` says a rename crossed from one disk to another.
fn crosses_devices(error: &io::Error) -> bool {
    const EXDEV: i32 = 18;
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    error.kind() == io::ErrorKind::CrossesDevices
        || match error.raw_os_error() {
            Some(EXDEV) => cfg!(unix),
            Some(ERROR_NOT_SAME_DEVICE) => cfg!(windows),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::{
        super::fs::{
            OsFs,
            faults::{Fault, FaultyFs, Op},
        },
        *,
    };

    /// An install of `kind` on `platform` in a temporary directory, its files reading `old`, and an update staged
    /// beside it reading `new`.
    struct Fixture {
        _directory: tempfile::TempDir,
        install: PathBuf,
        plan: SwapPlan,
    }

    fn files(kind: InstallKind, platform: Platform) -> &'static [&'static str] {
        match (kind, platform) {
            (InstallKind::Bare, Platform::Windows) => &["shaman.exe"],
            (InstallKind::Bare, _) => &["shaman"],
            (InstallKind::Desktop, Platform::Linux) => &["shaman", "shaman-desktop"],
            (InstallKind::Desktop, Platform::Windows) => {
                &["shaman.exe", "shaman-desktop.exe", "app-icon-256.png"]
            }
            (InstallKind::Desktop, Platform::MacOs) => {
                &["Contents/Helpers/shaman", "Contents/MacOS/shaman-desktop"]
            }
        }
    }

    fn fixture(kind: InstallKind, platform: Platform) -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("install");
        let unpacked = directory.path().join("staged/0.2.0/unpacked");
        std::fs::create_dir_all(&root).unwrap();
        let (install, payload) = match (kind, platform) {
            (InstallKind::Desktop, Platform::MacOs) => {
                (root.join("Shaman.app"), unpacked.join("Shaman.app"))
            }
            (InstallKind::Bare, _) => (
                root.join(files(kind, platform)[0]),
                unpacked.join("shaman-v0.2.0"),
            ),
            (InstallKind::Desktop, _) => (root.clone(), unpacked.join("shaman-desktop-v0.2.0")),
        };
        let write = |base: &Path, name: &str, text: &str| {
            let path = base.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        match kind {
            InstallKind::Bare => {
                std::fs::write(&install, "old").unwrap();
                write(&payload, files(kind, platform)[0], "new");
            }
            InstallKind::Desktop => {
                for name in files(kind, platform) {
                    write(&install, name, "old");
                    write(&payload, name, "new");
                }
            }
        }
        let staged_shaman = payload.join(files(kind, platform)[0]);
        let plan = SwapPlan::for_install(kind, &install, &payload, &staged_shaman, platform, "t1");
        Fixture {
            _directory: directory,
            install,
            plan,
        }
    }

    impl Fixture {
        fn read(&self, kind: InstallKind, platform: Platform) -> Vec<String> {
            match kind {
                InstallKind::Bare => vec![std::fs::read_to_string(&self.install).unwrap()],
                InstallKind::Desktop => files(kind, platform)
                    .iter()
                    .map(|name| std::fs::read_to_string(self.install.join(name)).unwrap())
                    .collect(),
            }
        }

        /// Every hidden sibling left beside the install.
        fn leftovers(&self) -> Vec<String> {
            let directory = match self.plan.items[0].target.parent() {
                Some(directory) => directory.to_path_buf(),
                None => return Vec::new(),
            };
            std::fs::read_dir(directory)
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with('.'))
                .collect()
        }
    }

    const EVERY_INSTALL: [(InstallKind, Platform); 6] = [
        (InstallKind::Bare, Platform::MacOs),
        (InstallKind::Bare, Platform::Linux),
        (InstallKind::Bare, Platform::Windows),
        (InstallKind::Desktop, Platform::MacOs),
        (InstallKind::Desktop, Platform::Linux),
        (InstallKind::Desktop, Platform::Windows),
    ];

    #[test]
    fn every_install_is_staged_swapped_and_committed_leaving_nothing_beside_it() {
        for (kind, platform) in EVERY_INSTALL {
            let fixture = fixture(kind, platform);
            let plan = &fixture.plan;
            plan.stage(&OsFs, 0).unwrap();
            assert!(plan.items.iter().all(|item| item.staged.exists()));
            plan.swap(&OsFs).unwrap();
            let new = vec!["new".to_owned(); fixture.read(kind, platform).len()];
            assert_eq!(
                fixture.read(kind, platform),
                new,
                "{kind:?} on {platform:?}"
            );
            assert!(plan.items.iter().all(|item| item.backup.exists()));
            assert_eq!(plan.commit(&OsFs), Vec::<PathBuf>::new());
            assert_eq!(
                fixture.leftovers(),
                Vec::<String>::new(),
                "{kind:?} on {platform:?}"
            );
        }
    }

    #[test]
    fn every_swap_is_put_back_whole() {
        for (kind, platform) in EVERY_INSTALL {
            let fixture = fixture(kind, platform);
            let plan = &fixture.plan;
            plan.stage(&OsFs, 0).unwrap();
            let swapped = plan.swap(&OsFs).unwrap();
            plan.reverse(&OsFs, &swapped).unwrap();
            let old = vec!["old".to_owned(); fixture.read(kind, platform).len()];
            assert_eq!(
                fixture.read(kind, platform),
                old,
                "{kind:?} on {platform:?}"
            );
            assert_eq!(
                fixture.leftovers(),
                Vec::<String>::new(),
                "{kind:?} on {platform:?}"
            );
        }
    }

    #[test]
    fn windows_backups_drop_the_exe_so_none_matches_on_path() {
        let fixture = fixture(InstallKind::Desktop, Platform::Windows);
        let backups: Vec<_> = fixture
            .plan
            .items
            .iter()
            .map(|item| {
                item.backup
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            backups,
            [
                ".shaman.old.t1",
                ".shaman-desktop.old.t1",
                ".app-icon-256.old.t1"
            ]
        );
    }

    #[test]
    fn a_second_file_that_fails_to_swap_puts_the_first_back_at_once() {
        let fixture = fixture(InstallKind::Desktop, Platform::Linux);
        let fs = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                io::Error::from(io::ErrorKind::PermissionDenied)
            })
            .to("shaman-desktop"),
        );
        fixture.plan.stage(&OsFs, 0).unwrap();
        let failure = fixture.plan.swap(&fs).unwrap_err();
        assert!(failure.0.contains("shaman-desktop"), "{failure}");
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Linux),
            ["old", "old"]
        );
        assert!(
            fixture.plan.items.iter().all(|item| !item.backup.exists()),
            "no backup is left once put back"
        );
    }

    #[test]
    fn a_staged_update_on_another_disk_is_copied_beside_the_install_and_left_staged_when_taken_back()
     {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let fs = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                io::Error::from(io::ErrorKind::CrossesDevices)
            })
            .to(".new."),
        );
        let staged = fixture.plan.stage(&fs, 0).unwrap();
        let item = &fixture.plan.items[0];
        assert!(fs.log().contains(&"CopyTree .Shaman.app.new.t1".to_owned()));
        assert!(item.staged.join("Contents/Helpers/shaman").is_file());
        assert!(
            item.source.exists(),
            "a copy leaves the staged update where it was"
        );
        fixture.plan.unstage(&fs, &staged);
        assert!(!item.staged.exists());
        assert!(item.source.join("Contents/Helpers/shaman").is_file());
    }

    #[test]
    fn a_moved_replacement_is_moved_back_so_the_staged_update_still_stands() {
        let fixture = fixture(InstallKind::Bare, Platform::Linux);
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let item = &fixture.plan.items[0];
        assert!(!item.source.exists());
        fixture.plan.unstage(&OsFs, &staged);
        assert_eq!(std::fs::read_to_string(&item.source).unwrap(), "new");
    }

    #[test]
    fn a_full_disk_is_found_before_anything_is_staged() {
        let fixture = fixture(InstallKind::Bare, Platform::Linux);
        let fs = FaultyFs::new().with_space(10);
        let failure = fixture.plan.stage(&fs, 50_000_000).unwrap_err();
        assert!(failure.0.contains("needs 50 MB free"), "{failure}");
        assert!(fixture.plan.items[0].source.exists());
        assert!(!fixture.plan.items[0].staged.exists());
    }

    #[test]
    fn a_disk_that_fills_while_staging_takes_back_what_was_staged() {
        let fixture = fixture(InstallKind::Desktop, Platform::Linux);
        let fs = FaultyFs::new()
            .failing(
                Fault::on(Op::Rename, || {
                    io::Error::from(io::ErrorKind::CrossesDevices)
                })
                .always(),
            )
            .failing(
                Fault::on(Op::CopyTree, || io::Error::from(io::ErrorKind::StorageFull))
                    .to("shaman-desktop"),
            );
        let failure = fixture.plan.stage(&fs, 0).unwrap_err();
        assert!(failure.0.contains("could not stage"), "{failure}");
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
        assert!(fixture.plan.items.iter().all(|item| item.source.exists()));
    }

    #[test]
    fn app_management_refusing_the_desktop_app_is_told_how_to_update_instead() {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let fs = FaultyFs::new().failing(Fault::on(Op::ProbeWrite, || {
            io::Error::from_raw_os_error(EPERM)
        }));
        let failure = fixture.plan.stage(&fs, 0).unwrap_err();
        assert_eq!(failure.0, crate::updater::install::APP_MANAGEMENT_BLOCKED);
        let bare = fixture_failure(InstallKind::Bare, Platform::MacOs);
        assert_ne!(bare, crate::updater::install::APP_MANAGEMENT_BLOCKED);
    }

    fn fixture_failure(kind: InstallKind, platform: Platform) -> String {
        let fixture = fixture(kind, platform);
        let fs = FaultyFs::new().failing(Fault::on(Op::ProbeWrite, || {
            io::Error::from_raw_os_error(EPERM)
        }));
        fixture.plan.stage(&fs, 0).unwrap_err().0
    }

    #[test]
    fn a_volume_that_cannot_exchange_swaps_the_bundle_in_two_renames() {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let fs = FaultyFs::new().failing(
            Fault::on(Op::Exchange, || io::Error::from(io::ErrorKind::Unsupported)).always(),
        );
        fixture.plan.stage(&fs, 0).unwrap();
        let swapped = fixture.plan.swap(&fs).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::MacOs),
            ["new", "new"]
        );
        fixture.plan.reverse(&fs, &swapped).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::MacOs),
            ["old", "old"]
        );
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn a_windows_executable_held_by_a_scan_is_renamed_once_it_is_let_go() {
        let fixture = fixture(InstallKind::Desktop, Platform::Windows);
        let fs = FaultyFs::new()
            .failing(
                Fault::on(Op::Rename, || io::Error::from_raw_os_error(32))
                    .to("shaman-desktop.exe")
                    .times(3),
            )
            .failing(
                Fault::on(Op::Rename, || io::Error::from_raw_os_error(5))
                    .to(".shaman.old.")
                    .times(2),
            );
        fixture.plan.stage(&OsFs, 0).unwrap();
        fixture.plan.swap(&fs).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Windows),
            ["new", "new", "new"]
        );
        assert_eq!(fs.pauses.lock().unwrap().len(), 5);
    }

    #[test]
    fn a_windows_backup_still_held_is_left_for_a_later_start() {
        let fixture = fixture(InstallKind::Bare, Platform::Windows);
        let fs = FaultyFs::new()
            .failing(Fault::on(Op::Remove, || io::Error::from_raw_os_error(5)).to(".shaman.old."));
        fixture.plan.stage(&OsFs, 0).unwrap();
        fixture.plan.swap(&OsFs).unwrap();
        assert_eq!(
            fixture.plan.commit(&fs),
            [fixture.plan.items[0].backup.clone()]
        );
    }

    #[test]
    fn a_file_the_update_does_not_carry_is_left_as_installed() {
        let fixture = fixture(InstallKind::Desktop, Platform::Windows);
        std::fs::remove_file(&fixture.plan.items[2].source).unwrap();
        fixture.plan.stage(&OsFs, 0).unwrap();
        let swapped = fixture.plan.swap(&OsFs).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Windows),
            ["new", "new", "old"]
        );
        fixture.plan.reverse(&OsFs, &swapped).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Windows),
            ["old", "old", "old"]
        );
    }
}
