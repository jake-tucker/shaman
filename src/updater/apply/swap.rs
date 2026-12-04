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
//! disk, so each swap is a rename. What a step did is kept item by item, so whatever fails is answered with whether
//! the install, and the staged update, still stand whole.

use std::{
    io,
    path::{Path, PathBuf},
};

use super::disk::{ApplyFs, retrying, sibling};
use crate::{
    protocol::update::{InstallKind, JournalReplacement, ManualReason},
    updater::Platform,
};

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
    /// Whether an update may leave it out — an icon an older release lacked — and leave the installed one be.
    pub(crate) optional: bool,
}

/// Why an apply could not go on, as its reader is told, and why it must be installed by hand where that is why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApplyFailure {
    pub(crate) message: String,
    pub(crate) manual: Option<ManualReason>,
}

impl From<String> for ApplyFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            manual: None,
        }
    }
}

impl std::fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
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

/// How a replacement came to wait beside the install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Staging {
    /// The update does not carry it, and the installed one is left be.
    NotCarried,
    /// Moved there from where staging unpacked it, which it must be moved back to.
    Moved,
    /// Copied there from another disk, where staging unpacked it still stands.
    Copied,
}

/// The replacements staged beside the install, each with how it came there.
#[derive(Debug)]
pub(crate) struct Staged {
    items: Vec<(SwapItem, Staging)>,
}

/// Why staging failed, and whether the staged update still stands whole to be applied again.
#[derive(Debug)]
pub(crate) struct StageRefused {
    pub(crate) failure: ApplyFailure,
    pub(crate) payload_intact: bool,
}

/// What the swap did to one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Swap {
    /// Nothing: the update does not carry it.
    NotCarried,
    /// Replaced what was installed, which is set aside.
    Replaced,
    /// Put in place where nothing was installed.
    Added,
}

/// What a swap did, item by item.
#[derive(Debug)]
pub(crate) struct Swapped {
    items: Vec<(SwapItem, Swap)>,
}

/// Why a swap failed, and whether the install was put back as it was.
#[derive(Debug)]
pub(crate) struct SwapRefused {
    pub(crate) failure: ApplyFailure,
    pub(crate) install_restored: bool,
}

/// One item's swap failing: why, and whether that item was put back as installed.
struct ItemRefused {
    error: io::Error,
    restored: bool,
}

impl ItemRefused {
    fn restored(error: io::Error) -> Self {
        Self {
            error,
            restored: true,
        }
    }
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
        let item = |target: PathBuf, source: PathBuf, optional: bool| {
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
                optional,
            }
        };
        let within = |names: &[(&str, bool)]| -> Vec<SwapItem> {
            names
                .iter()
                .map(|(name, optional)| {
                    item(install_path.join(name), payload_root.join(name), *optional)
                })
                .collect()
        };
        let items = match (kind, platform) {
            (InstallKind::Bare, _) => vec![item(
                install_path.to_path_buf(),
                staged_shaman.to_path_buf(),
                false,
            )],
            (InstallKind::Desktop, Platform::MacOs) => vec![item(
                install_path.to_path_buf(),
                payload_root.to_path_buf(),
                false,
            )],
            (InstallKind::Desktop, Platform::Linux) => {
                within(&[("shaman", false), ("shaman-desktop", false)])
            }
            (InstallKind::Desktop, Platform::Windows) => within(&[
                ("shaman.exe", false),
                ("shaman-desktop.exe", false),
                ("app-icon-256.png", true),
            ]),
        };
        Self {
            platform,
            kind,
            style,
            items,
        }
    }

    /// Each item as the apply's journal names it, so a later start can put back what a helper that never finished
    /// left half done.
    pub(crate) fn replacements(&self) -> Vec<JournalReplacement> {
        self.items
            .iter()
            .map(|item| JournalReplacement {
                installed: item.target.clone(),
                staged: item.staged.clone(),
                set_aside: item.backup.clone(),
            })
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

    /// Stages each replacement beside the install while the running Server still serves: checks that the staged
    /// update carries every part it must, that the install may be changed — on macOS within the app bundle itself,
    /// which App Management guards — and that its disk holds `room_needed` bytes besides, then moves each replacement
    /// there, or copies it where it is on another disk. A part the update may leave out is left as installed. On
    /// any failure what was staged is taken back, and nothing installed was touched.
    pub(crate) fn stage(
        &self,
        disk: &dyn ApplyFs,
        room_needed: u64,
    ) -> Result<Staged, StageRefused> {
        let refused = |failure| StageRefused {
            failure,
            payload_intact: true,
        };
        if let Some(missing) = self
            .items
            .iter()
            .find(|item| !item.optional && !disk.exists(&item.source))
        {
            return Err(StageRefused {
                failure: ApplyFailure::from(format!(
                    "the staged update is missing {}",
                    missing.source.display()
                )),
                payload_intact: false,
            });
        }
        let mut probed = self.directories();
        if self.style == Style::Exchange {
            probed.extend(
                self.items
                    .iter()
                    .map(|item| item.target.join("Contents"))
                    .filter(|contents| disk.exists(contents)),
            );
        }
        for directory in probed {
            disk.probe_write(&directory)
                .map_err(|error| refused(self.failure("could not change the install", &error)))?;
        }
        for directory in self.directories() {
            let room = disk.available_space(&directory).map_err(|error| {
                refused(self.failure(
                    "could not tell how much room the install's disk has",
                    &error,
                ))
            })?;
            if room < room_needed {
                return Err(refused(ApplyFailure::from(format!(
                    "the update needs {} MB free beside the install at {}, and only {} MB is",
                    room_needed.div_ceil(1_000_000),
                    directory.display(),
                    room / 1_000_000
                ))));
            }
        }
        let mut staged = Staged { items: Vec::new() };
        for item in &self.items {
            if !disk.exists(&item.source) {
                staged.items.push((item.clone(), Staging::NotCarried));
                continue;
            }
            // Something left at the staged path by a helper that never finished is in the way.
            let _ = disk.remove(&item.staged);
            let placed = match disk.rename(&item.source, &item.staged) {
                Ok(()) => Ok(Staging::Moved),
                Err(error) if crosses_devices(&error) => disk
                    .copy_tree(&item.source, &item.staged)
                    .map(|()| Staging::Copied)
                    .inspect_err(|_| {
                        let _ = disk.remove(&item.staged);
                    }),
                Err(error) => Err(error),
            };
            match placed {
                Ok(staging) => staged.items.push((item.clone(), staging)),
                Err(error) => {
                    let payload_intact = self.unstage(disk, &staged);
                    return Err(StageRefused {
                        failure: self
                            .failure("could not stage the update beside the install", &error),
                        payload_intact,
                    });
                }
            }
        }
        Ok(staged)
    }

    /// Takes back what [`Self::stage`] staged: what it moved, moved back where staging unpacked it, and what it
    /// copied, removed. Answers whether the staged update stands whole again; one a swap consumed part of, or that
    /// could not be moved back, does not.
    pub(crate) fn unstage(&self, disk: &dyn ApplyFs, staged: &Staged) -> bool {
        let mut intact = true;
        for (item, staging) in &staged.items {
            match staging {
                Staging::NotCarried => {}
                Staging::Copied => {
                    let _ = disk.remove(&item.staged);
                }
                Staging::Moved if !disk.exists(&item.staged) => intact = false,
                Staging::Moved => {
                    if let Err(error) = disk.rename(&item.staged, &item.source) {
                        tracing::warn!(
                            "could not take back the update staged at {}: {error}",
                            item.staged.display()
                        );
                        let _ = disk.remove(&item.staged);
                        intact = false;
                    }
                }
            }
        }
        intact
    }

    /// Puts every staged replacement in place, setting each installed one aside. Where any fails, those already
    /// swapped are put back at once, and the failure answered with whether the install stands as it was.
    pub(crate) fn swap(&self, disk: &dyn ApplyFs, staged: &Staged) -> Result<Swapped, SwapRefused> {
        let mut swapped = Swapped { items: Vec::new() };
        for (item, staging) in &staged.items {
            if *staging == Staging::NotCarried {
                swapped.items.push((item.clone(), Swap::NotCarried));
                continue;
            }
            match self.swap_one(disk, item) {
                Ok(done) => swapped.items.push((item.clone(), done)),
                Err(refused) => {
                    let failure = self.failure(
                        &format!("could not replace {}", item.target.display()),
                        &refused.error,
                    );
                    let reversed = self.reverse(disk, &swapped);
                    let install_restored = refused.restored && reversed.is_ok();
                    let failure = match reversed {
                        Ok(()) if refused.restored => failure,
                        Ok(()) => ApplyFailure {
                            message: format!(
                                "{failure}; and it could not be put back as installed"
                            ),
                            manual: failure.manual,
                        },
                        Err(reversal) => ApplyFailure {
                            message: format!("{failure}; {reversal}"),
                            manual: failure.manual,
                        },
                    };
                    return Err(SwapRefused {
                        failure,
                        install_restored,
                    });
                }
            }
        }
        Ok(swapped)
    }

    fn swap_one(&self, disk: &dyn ApplyFs, item: &SwapItem) -> Result<Swap, ItemRefused> {
        let installed = disk.exists(&item.target);
        let done = if installed {
            Swap::Replaced
        } else {
            Swap::Added
        };
        match self.style {
            Style::Replace => {
                if installed {
                    let _ = disk.remove(&item.backup);
                    disk.hard_link(&item.target, &item.backup)
                        .map_err(ItemRefused::restored)?;
                }
                disk.rename(&item.staged, &item.target)
                    .map_err(|error| {
                        let _ = disk.remove(&item.backup);
                        ItemRefused::restored(error)
                    })
                    .map(|()| done)
            }
            Style::Aside => {
                let retried =
                    |attempt: &dyn Fn() -> io::Result<()>| retrying(disk, self.platform, attempt);
                if installed {
                    retried(&|| disk.rename(&item.target, &item.backup))
                        .map_err(ItemRefused::restored)?;
                }
                retried(&|| disk.rename(&item.staged, &item.target))
                    .map_err(|error| ItemRefused {
                        restored: !installed
                            || retried(&|| disk.rename(&item.backup, &item.target)).is_ok(),
                        error,
                    })
                    .map(|()| done)
            }
            Style::Exchange => match disk.exchange(&item.staged, &item.target) {
                Ok(()) => disk
                    .rename(&item.staged, &item.backup)
                    .map_err(|error| ItemRefused {
                        // The old bundle is where the new one waited; put both back rather than leave it unnamed.
                        restored: disk.exchange(&item.staged, &item.target).is_ok(),
                        error,
                    })
                    .map(|()| done),
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    if installed {
                        disk.rename(&item.target, &item.backup)
                            .map_err(ItemRefused::restored)?;
                    }
                    disk.rename(&item.staged, &item.target)
                        .map_err(|error| ItemRefused {
                            restored: !installed || disk.rename(&item.backup, &item.target).is_ok(),
                            error,
                        })
                        .map(|()| done)
                }
                Err(error) => Err(ItemRefused::restored(error)),
            },
        }
    }

    /// Puts back what `swapped` replaced, so the install is as it was before the swap; the replacements are removed,
    /// or on Windows set aside where they cannot be.
    pub(crate) fn reverse(
        &self,
        disk: &dyn ApplyFs,
        swapped: &Swapped,
    ) -> Result<(), ApplyFailure> {
        let mut failures = Vec::new();
        for (item, done) in swapped.items.iter().rev() {
            if let Err(error) = self.reverse_one(disk, item, *done) {
                failures.push(format!(
                    "could not put back {}: {error}",
                    item.target.display()
                ));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(ApplyFailure::from(failures.join("; ")))
        }
    }

    fn reverse_one(&self, disk: &dyn ApplyFs, item: &SwapItem, done: Swap) -> io::Result<()> {
        match (done, self.style) {
            (Swap::NotCarried, _) => Ok(()),
            (Swap::Added, Style::Replace | Style::Exchange) => disk.remove(&item.target),
            (Swap::Replaced, Style::Replace) => disk.rename(&item.backup, &item.target),
            (_, Style::Aside) => {
                // The replacement may still be held for a moment; set it aside under a name the startup sweep knows.
                let failed = PathBuf::from(format!("{}.failed", item.backup.display()));
                if disk.exists(&item.target) {
                    retrying(disk, self.platform, || disk.rename(&item.target, &failed))?;
                    let _ = disk.remove(&failed);
                }
                if done == Swap::Replaced {
                    retrying(disk, self.platform, || {
                        disk.rename(&item.backup, &item.target)
                    })?;
                }
                Ok(())
            }
            (Swap::Replaced, Style::Exchange) => match disk.exchange(&item.backup, &item.target) {
                Ok(()) => disk.remove(&item.backup),
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    // Named as a recovery names what it sets aside, so one after a kill here tells it apart.
                    let failed = PathBuf::from(format!("{}.failed", item.backup.display()));
                    let _ = disk.remove(&failed);
                    disk.rename(&item.target, &failed)?;
                    disk.rename(&item.backup, &item.target)?;
                    disk.remove(&failed)
                }
                Err(error) => Err(error),
            },
        }
    }

    /// Lets go of what the swap set aside, once the update is committed. What cannot be removed yet — an executable
    /// Windows still runs, for a TUI or a Keeper still open on it — is left for a later start's sweep, and answered.
    pub(crate) fn commit(&self, disk: &dyn ApplyFs, swapped: &Swapped) -> Vec<PathBuf> {
        let mut left = Vec::new();
        for (item, done) in &swapped.items {
            if *done == Swap::Replaced
                && disk.exists(&item.backup)
                && let Err(error) = disk.remove(&item.backup)
            {
                tracing::info!(
                    "left {} for a later start to remove: {error}",
                    item.backup.display()
                );
                left.push(item.backup.clone());
            }
            let _ = disk.remove(&item.staged);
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
            return ApplyFailure {
                message: crate::updater::install::APP_MANAGEMENT_BLOCKED.to_owned(),
                manual: Some(ManualReason::AppManagementDenied),
            };
        }
        ApplyFailure::from(format!("{doing}: {error}"))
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
        super::disk::{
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
            let staged = plan.stage(&OsFs, 0).unwrap();
            assert!(plan.items.iter().all(|item| item.staged.exists()));
            let swapped = plan.swap(&OsFs, &staged).unwrap();
            let new = vec!["new".to_owned(); fixture.read(kind, platform).len()];
            assert_eq!(
                fixture.read(kind, platform),
                new,
                "{kind:?} on {platform:?}"
            );
            assert!(plan.items.iter().all(|item| item.backup.exists()));
            assert_eq!(plan.commit(&OsFs, &swapped), Vec::<PathBuf>::new());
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
            let staged = plan.stage(&OsFs, 0).unwrap();
            let swapped = plan.swap(&OsFs, &staged).unwrap();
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
            assert!(
                !plan.unstage(&OsFs, &staged),
                "the swap consumed the staged update"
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
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                io::Error::from(io::ErrorKind::PermissionDenied)
            })
            .to("shaman-desktop"),
        );
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let refused = fixture.plan.swap(&disk, &staged).unwrap_err();
        assert!(
            refused.failure.message.contains("shaman-desktop"),
            "{}",
            refused.failure
        );
        assert!(refused.install_restored);
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Linux),
            ["old", "old"]
        );
        assert!(
            fixture.plan.items.iter().all(|item| !item.backup.exists()),
            "no backup is left once put back"
        );
        assert!(
            !fixture.plan.unstage(&OsFs, &staged),
            "the first file's replacement was consumed, so the staged update stands whole no longer"
        );
    }

    #[test]
    fn a_swap_that_cannot_be_put_back_says_so() {
        let fixture = fixture(InstallKind::Bare, Platform::Windows);
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                io::Error::from(io::ErrorKind::PermissionDenied)
            })
            .to("shaman.exe")
            .times(2),
        );
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let refused = fixture.plan.swap(&disk, &staged).unwrap_err();
        assert!(!refused.install_restored, "{}", refused.failure);
        assert!(
            fixture.plan.items[0].backup.exists(),
            "what was installed is still set aside, never removed"
        );
    }

    #[test]
    fn a_staged_update_on_another_disk_is_copied_beside_the_install_and_left_staged_when_taken_back()
     {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                io::Error::from(io::ErrorKind::CrossesDevices)
            })
            .to(".new."),
        );
        let staged = fixture.plan.stage(&disk, 0).unwrap();
        let item = &fixture.plan.items[0];
        assert!(
            disk.log()
                .contains(&"CopyTree .Shaman.app.new.t1".to_owned())
        );
        assert!(item.staged.join("Contents/Helpers/shaman").is_file());
        assert!(
            item.source.exists(),
            "a copy leaves the staged update where it was"
        );
        assert!(fixture.plan.unstage(&disk, &staged));
        assert!(!item.staged.exists());
        assert!(item.source.join("Contents/Helpers/shaman").is_file());
    }

    #[test]
    fn a_moved_replacement_is_moved_back_so_the_staged_update_still_stands() {
        let fixture = fixture(InstallKind::Bare, Platform::Linux);
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let item = &fixture.plan.items[0];
        assert!(!item.source.exists());
        assert!(fixture.plan.unstage(&OsFs, &staged));
        assert_eq!(std::fs::read_to_string(&item.source).unwrap(), "new");
    }

    #[test]
    fn a_replacement_that_cannot_be_moved_back_leaves_no_staged_update_standing() {
        let fixture = fixture(InstallKind::Bare, Platform::Linux);
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                io::Error::from(io::ErrorKind::PermissionDenied)
            })
            .to("shaman-v0.2.0"),
        );
        assert!(!fixture.plan.unstage(&disk, &staged));
    }

    #[test]
    fn a_full_disk_is_found_before_anything_is_staged() {
        let fixture = fixture(InstallKind::Bare, Platform::Linux);
        let disk = FaultyFs::new().with_space(10);
        let refused = fixture.plan.stage(&disk, 50_000_000).unwrap_err();
        assert!(
            refused.failure.message.contains("needs 50 MB free"),
            "{}",
            refused.failure
        );
        assert!(refused.payload_intact);
        assert!(fixture.plan.items[0].source.exists());
        assert!(!fixture.plan.items[0].staged.exists());
    }

    #[test]
    fn a_disk_that_fills_while_staging_takes_back_what_was_staged() {
        let fixture = fixture(InstallKind::Desktop, Platform::Linux);
        let disk = FaultyFs::new()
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
        let refused = fixture.plan.stage(&disk, 0).unwrap_err();
        assert!(
            refused.failure.message.contains("could not stage"),
            "{}",
            refused.failure
        );
        assert!(refused.payload_intact);
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
        assert!(fixture.plan.items.iter().all(|item| item.source.exists()));
    }

    #[test]
    fn a_staged_update_missing_a_part_it_must_carry_is_refused_before_anything_is_touched() {
        let fixture = fixture(InstallKind::Desktop, Platform::Linux);
        std::fs::remove_file(&fixture.plan.items[1].source).unwrap();
        let refused = fixture.plan.stage(&OsFs, 0).unwrap_err();
        assert!(
            refused.failure.message.contains("missing"),
            "{}",
            refused.failure
        );
        assert!(!refused.payload_intact);
        assert!(!fixture.plan.items[0].staged.exists());
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Linux),
            ["old", "old"]
        );
    }

    #[test]
    fn app_management_guarding_the_bundle_itself_is_found_before_the_server_stops() {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let disk = FaultyFs::new().failing(
            Fault::on(Op::ProbeWrite, || io::Error::from_raw_os_error(EPERM)).to("Contents"),
        );
        let refused = fixture.plan.stage(&disk, 0).unwrap_err();
        assert_eq!(
            refused.failure.message,
            crate::updater::install::APP_MANAGEMENT_BLOCKED
        );
        assert_eq!(
            refused.failure.manual,
            Some(ManualReason::AppManagementDenied)
        );
        assert!(refused.payload_intact);
        let bare = fixture_failure(InstallKind::Bare, Platform::MacOs);
        assert_ne!(bare, crate::updater::install::APP_MANAGEMENT_BLOCKED);
    }

    fn fixture_failure(kind: InstallKind, platform: Platform) -> String {
        let fixture = fixture(kind, platform);
        let disk = FaultyFs::new().failing(Fault::on(Op::ProbeWrite, || {
            io::Error::from_raw_os_error(EPERM)
        }));
        fixture.plan.stage(&disk, 0).unwrap_err().failure.message
    }

    #[test]
    fn app_management_refusing_the_exchange_leaves_the_staged_update_to_be_applied_again() {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let disk = FaultyFs::new()
            .failing(Fault::on(Op::Exchange, || io::Error::from_raw_os_error(EPERM)).always());
        let staged = fixture.plan.stage(&disk, 0).unwrap();
        let refused = fixture.plan.swap(&disk, &staged).unwrap_err();
        assert_eq!(
            refused.failure.message,
            crate::updater::install::APP_MANAGEMENT_BLOCKED
        );
        assert_eq!(
            refused.failure.manual,
            Some(ManualReason::AppManagementDenied)
        );
        assert!(refused.install_restored);
        assert!(
            fixture.plan.unstage(&disk, &staged),
            "so the user may grant access and retry"
        );
        assert!(
            fixture.plan.items[0]
                .source
                .join("Contents/Helpers/shaman")
                .is_file()
        );
    }

    #[test]
    fn a_volume_that_cannot_exchange_swaps_the_bundle_in_two_renames() {
        let fixture = fixture(InstallKind::Desktop, Platform::MacOs);
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Exchange, || io::Error::from(io::ErrorKind::Unsupported)).always(),
        );
        let staged = fixture.plan.stage(&disk, 0).unwrap();
        let swapped = fixture.plan.swap(&disk, &staged).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::MacOs),
            ["new", "new"]
        );
        fixture.plan.reverse(&disk, &swapped).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::MacOs),
            ["old", "old"]
        );
        assert_eq!(fixture.leftovers(), Vec::<String>::new());
    }

    #[test]
    fn a_windows_executable_held_by_a_scan_is_renamed_once_it_is_let_go() {
        let fixture = fixture(InstallKind::Desktop, Platform::Windows);
        let disk = FaultyFs::new()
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
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        fixture.plan.swap(&disk, &staged).unwrap();
        assert_eq!(
            fixture.read(InstallKind::Desktop, Platform::Windows),
            ["new", "new", "new"]
        );
        assert_eq!(disk.pauses.lock().unwrap().len(), 5);
    }

    #[test]
    fn a_windows_backup_still_held_is_left_for_a_later_start() {
        let fixture = fixture(InstallKind::Bare, Platform::Windows);
        let disk = FaultyFs::new()
            .failing(Fault::on(Op::Remove, || io::Error::from_raw_os_error(5)).to(".shaman.old."));
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let swapped = fixture.plan.swap(&OsFs, &staged).unwrap();
        assert_eq!(
            fixture.plan.commit(&disk, &swapped),
            [fixture.plan.items[0].backup.clone()]
        );
    }

    #[test]
    fn the_icon_alone_may_be_left_out_and_is_left_as_installed() {
        let fixture = fixture(InstallKind::Desktop, Platform::Windows);
        std::fs::remove_file(&fixture.plan.items[2].source).unwrap();
        let staged = fixture.plan.stage(&OsFs, 0).unwrap();
        let swapped = fixture.plan.swap(&OsFs, &staged).unwrap();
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

    // ── Killed at every step ────────────────────────────────────────────────

    mod killed {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        use super::*;
        use crate::{
            protocol::{
                SessionTimestamp,
                update::{ApplyJournal, ApplyPhase, NewServer},
            },
            updater::apply::journal::{self, Recovery},
        };

        /// The identity the new version's `shaman` has in `fixture`, read before staging moves it.
        fn target_identity(fixture: &Fixture, kind: InstallKind, platform: Platform) -> String {
            let item = &fixture.plan.items[0];
            let shaman = match (kind, platform) {
                (InstallKind::Desktop, Platform::MacOs) => {
                    item.source.join("Contents/Helpers/shaman")
                }
                _ => item.source.clone(),
            };
            crate::build_identity::for_executable(shaman).unwrap()
        }

        struct Store {
            _directory: tempfile::TempDir,
            updates: PathBuf,
            data: PathBuf,
        }

        fn store() -> Store {
            let directory = tempfile::tempdir().unwrap();
            let data = directory.path().join("data");
            let updates = data.join("updates");
            std::fs::create_dir_all(&updates).unwrap();
            Store {
                _directory: directory,
                updates,
                data,
            }
        }

        fn entry(
            plan: &SwapPlan,
            phase: ApplyPhase,
            new_server: NewServer,
            identity: &str,
            db_backup_path: Option<PathBuf>,
        ) -> ApplyJournal {
            ApplyJournal {
                from_version: "0.1.0".to_owned(),
                target_version: "0.2.0".to_owned(),
                phase,
                install_kind: plan.kind,
                started_at: SessionTimestamp(1),
                replacements: plan.replacements(),
                db_backup_path,
                target_identity: Some(identity.to_owned()),
                new_server,
                db_existed: None,
                rollback_notice: None,
            }
        }

        /// Runs `step` on a disk that dies before its `change`-th change, answering whether it died.
        fn killed_at(change: usize, step: impl FnOnce(&FaultyFs)) -> bool {
            let disk = FaultyFs::new().crashing_at(change);
            catch_unwind(AssertUnwindSafe(|| step(&disk))).is_err()
        }

        fn recovered(fixture: &Fixture, store: &Store, entry: &ApplyJournal) -> Recovery {
            let recovery = journal::recover(&OsFs, &store.updates, &store.data, Some(entry));
            assert!(
                matches!(recovery, Recovery::Resolved { .. }),
                "{recovery:?}"
            );
            assert_eq!(fixture.leftovers(), Vec::<String>::new());
            recovery
        }

        fn every(kind: InstallKind, platform: Platform, text: &str, fixture: &Fixture) {
            let expected = vec![text.to_owned(); fixture.read(kind, platform).len()];
            assert_eq!(
                fixture.read(kind, platform),
                expected,
                "{kind:?} on {platform:?}"
            );
        }

        #[test]
        fn a_swap_killed_at_any_step_is_put_back_to_the_old_version() {
            for (kind, platform) in EVERY_INSTALL {
                for change in 0.. {
                    let fixture = fixture(kind, platform);
                    let identity = target_identity(&fixture, kind, platform);
                    let store = store();
                    let staged = fixture.plan.stage(&OsFs, 0).unwrap();
                    if !killed_at(change, |disk| {
                        let _ = fixture.plan.swap(disk, &staged);
                    }) {
                        assert!(change > 0, "{kind:?} on {platform:?} was never killed");
                        break;
                    }
                    let entry = entry(
                        &fixture.plan,
                        ApplyPhase::Replacing,
                        NewServer::NotStarted,
                        &identity,
                        None,
                    );
                    recovered(&fixture, &store, &entry);
                    every(kind, platform, "old", &fixture);
                }
            }
        }

        #[test]
        fn a_swap_killed_while_putting_itself_back_is_put_back_to_the_old_version() {
            for (kind, platform) in EVERY_INSTALL {
                for change in 0.. {
                    let fixture = fixture(kind, platform);
                    let identity = target_identity(&fixture, kind, platform);
                    let store = store();
                    let staged = fixture.plan.stage(&OsFs, 0).unwrap();
                    let swapped = fixture.plan.swap(&OsFs, &staged).unwrap();
                    if !killed_at(change, |disk| {
                        let _ = fixture.plan.reverse(disk, &swapped);
                    }) {
                        assert!(change > 0, "{kind:?} on {platform:?} was never killed");
                        break;
                    }
                    let entry = entry(
                        &fixture.plan,
                        ApplyPhase::Replacing,
                        NewServer::NotStarted,
                        &identity,
                        None,
                    );
                    recovered(&fixture, &store, &entry);
                    every(kind, platform, "old", &fixture);
                }
            }
        }

        #[test]
        fn an_update_killed_at_any_step_of_committing_is_finished_in_lockstep() {
            for (kind, platform) in EVERY_INSTALL {
                for change in 0.. {
                    let fixture = fixture(kind, platform);
                    let identity = target_identity(&fixture, kind, platform);
                    let store = store();
                    let staged = fixture.plan.stage(&OsFs, 0).unwrap();
                    let swapped = fixture.plan.swap(&OsFs, &staged).unwrap();
                    if !killed_at(change, |disk| {
                        let _ = fixture.plan.commit(disk, &swapped);
                    }) {
                        assert!(change > 0, "{kind:?} on {platform:?} was never killed");
                        break;
                    }
                    let entry = entry(
                        &fixture.plan,
                        ApplyPhase::Committing,
                        NewServer::Started,
                        &identity,
                        None,
                    );
                    let recovery = recovered(&fixture, &store, &entry);
                    assert_eq!(recovery, Recovery::Resolved { restored: false });
                    every(kind, platform, "new", &fixture);
                }
            }
        }

        #[test]
        fn a_rollback_killed_at_any_step_is_finished_with_the_database() {
            for (kind, platform) in EVERY_INSTALL {
                for change in 0.. {
                    let fixture = fixture(kind, platform);
                    let identity = target_identity(&fixture, kind, platform);
                    let store = store();
                    let copy = store.updates.join("backup/0.1.0/shaman.db");
                    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
                    std::fs::write(&copy, "before").unwrap();
                    std::fs::write(store.data.join("shaman.db"), "migrated").unwrap();
                    let staged = fixture.plan.stage(&OsFs, 0).unwrap();
                    fixture.plan.swap(&OsFs, &staged).unwrap();
                    let entry = entry(
                        &fixture.plan,
                        ApplyPhase::RollingBack,
                        NewServer::EndedUnready,
                        &identity,
                        Some(copy),
                    );
                    if !killed_at(change, |disk| {
                        let _ = journal::recover(disk, &store.updates, &store.data, Some(&entry));
                    }) {
                        assert!(change > 0, "{kind:?} on {platform:?} was never killed");
                        break;
                    }
                    recovered(&fixture, &store, &entry);
                    every(kind, platform, "old", &fixture);
                    assert_eq!(
                        std::fs::read_to_string(store.data.join("shaman.db")).unwrap(),
                        "before"
                    );
                }
            }
        }

        #[test]
        fn a_rollback_that_cannot_show_the_new_server_served_nothing_keeps_the_new_version_and_its_database()
         {
            for new_server in [NewServer::Started, NewServer::Unknown] {
                let fixture = fixture(InstallKind::Desktop, Platform::Linux);
                let identity = target_identity(&fixture, InstallKind::Desktop, Platform::Linux);
                let store = store();
                let copy = store.updates.join("backup/0.1.0/shaman.db");
                std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
                std::fs::write(&copy, "before").unwrap();
                std::fs::write(store.data.join("shaman.db"), "served since").unwrap();
                let staged = fixture.plan.stage(&OsFs, 0).unwrap();
                fixture.plan.swap(&OsFs, &staged).unwrap();
                let entry = entry(
                    &fixture.plan,
                    ApplyPhase::RollingBack,
                    new_server,
                    &identity,
                    Some(copy),
                );
                recovered(&fixture, &store, &entry);
                every(InstallKind::Desktop, Platform::Linux, "new", &fixture);
                assert_eq!(
                    std::fs::read_to_string(store.data.join("shaman.db")).unwrap(),
                    "served since",
                    "never put back once the new version may have served"
                );
                assert_eq!(
                    std::fs::read_to_string(
                        store.updates.join("kept-before-0.2.0/0.1.0/shaman.db")
                    )
                    .unwrap(),
                    "before",
                    "the copy is kept, not restored"
                );
            }
        }

        #[test]
        fn a_database_that_cannot_be_put_back_leaves_the_binaries_and_the_journal_as_they_are() {
            let fixture = fixture(InstallKind::Bare, Platform::Linux);
            let identity = target_identity(&fixture, InstallKind::Bare, Platform::Linux);
            let store = store();
            let copy = store.updates.join("backup/0.1.0/shaman.db");
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::write(&copy, "before").unwrap();
            let staged = fixture.plan.stage(&OsFs, 0).unwrap();
            fixture.plan.swap(&OsFs, &staged).unwrap();
            let entry = entry(
                &fixture.plan,
                ApplyPhase::RollingBack,
                NewServer::EndedUnready,
                &identity,
                Some(copy.clone()),
            );
            let disk = FaultyFs::new().failing(
                Fault::on(Op::CopyFile, || io::Error::from(io::ErrorKind::StorageFull)).always(),
            );
            assert!(matches!(
                journal::recover(&disk, &store.updates, &store.data, Some(&entry)),
                Recovery::Kept(_)
            ));
            every(InstallKind::Bare, Platform::Linux, "new", &fixture);
            assert!(copy.exists());
            assert!(fixture.plan.items[0].backup.exists());
        }

        #[test]
        fn a_set_aside_windows_still_runs_is_left_for_its_sweep_and_the_update_finished() {
            let fixture = fixture(InstallKind::Desktop, Platform::Windows);
            let identity = target_identity(&fixture, InstallKind::Desktop, Platform::Windows);
            let store = store();
            let staged = fixture.plan.stage(&OsFs, 0).unwrap();
            fixture.plan.swap(&OsFs, &staged).unwrap();
            let entry = entry(
                &fixture.plan,
                ApplyPhase::Committing,
                NewServer::Started,
                &identity,
                None,
            );
            let disk = FaultyFs::new().failing(
                Fault::on(Op::Remove, || io::Error::from_raw_os_error(5))
                    .to(".shaman.old.")
                    .always(),
            );
            assert_eq!(
                journal::recover(&disk, &store.updates, &store.data, Some(&entry)),
                Recovery::Resolved { restored: false }
            );
            every(InstallKind::Desktop, Platform::Windows, "new", &fixture);
            assert_eq!(fixture.leftovers(), [".shaman.old.t1"]);
        }

        #[test]
        fn a_file_only_linked_aside_is_no_restore() {
            let fixture = fixture(InstallKind::Bare, Platform::Linux);
            let identity = target_identity(&fixture, InstallKind::Bare, Platform::Linux);
            let store = store();
            fixture.plan.stage(&OsFs, 0).unwrap();
            let item = &fixture.plan.items[0];
            std::fs::hard_link(&item.target, &item.backup).unwrap();
            let entry = entry(
                &fixture.plan,
                ApplyPhase::Replacing,
                NewServer::NotStarted,
                &identity,
                None,
            );
            assert_eq!(
                recovered(&fixture, &store, &entry),
                Recovery::Resolved { restored: false }
            );
            every(InstallKind::Bare, Platform::Linux, "old", &fixture);
        }
    }
}
