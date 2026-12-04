//! What is installed, where, and whether it may update itself (ADR-0099): read from the canonical path of this
//! executable, never from anything a caller says, and held to whether that place lasts, whether a package manager
//! owns it, and whether its user may write there. A build that may not update itself still checks and tells its
//! reader how to upgrade, in words kept here once for every Client; it never asks for elevation.

use std::path::{Component, Path, PathBuf};

use shaman_managed_client::temporary::{TEMPORARY_DIRECTORIES, within_temporary};

use super::access::InstallTarget;
use crate::protocol::update::{
    ExternalManager, InstallKind, ManualGuidance, ManualReason, UpdateEligibility,
};

/// The one-line installers a reader upgrades by where an updater cannot.
pub(crate) const INSTALL_SH: &str = "curl -fsSL https://raw.githubusercontent.com/jake-tucker/shaman/main/scripts/install.sh | bash";
pub(crate) const INSTALL_PS1: &str =
    "irm https://raw.githubusercontent.com/jake-tucker/shaman/main/scripts/install.ps1 | iex";

/// What a reader is told where macOS's App Management kept an update from changing the desktop app, as it does an
/// update asked for from a terminal it has not granted that access.
pub(crate) const APP_MANAGEMENT_BLOCKED: &str = "macOS blocked modifying Shaman.app from this terminal. Update from \
     inside the Shaman desktop app, grant App Management access in System Settings, or re-run install.sh.";

/// The guidance for an update macOS's App Management kept from changing the desktop app: the one-line installer, which
/// replaces the app as a download would, or `release_url`, where the release is to be had by hand.
pub(crate) fn app_management_guidance(release_url: Option<String>) -> ManualGuidance {
    ManualGuidance {
        reason: ManualReason::AppManagementDenied,
        message: APP_MANAGEMENT_BLOCKED.to_owned(),
        suggested_command: Some(INSTALL_SH.to_owned()),
        release_url,
    }
}

/// The guidance for an apply that failed for `reason`, which only App Management gives: every other reason is known
/// before an apply is let begin.
pub(crate) fn apply_guidance(
    reason: ManualReason,
    release_url: Option<String>,
) -> Option<ManualGuidance> {
    (reason == ManualReason::AppManagementDenied).then(|| app_management_guidance(release_url))
}

/// The platform an install is classified on, so every platform's rules are tested on every machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    MacOs,
    Windows,
    Linux,
}

impl Platform {
    pub(crate) const fn this() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    fn ignores_case(self) -> bool {
        self != Self::Linux
    }

    /// The file name of the executable `name` on this platform.
    pub(crate) fn exe(self, name: &str) -> String {
        match self {
            Self::Windows => format!("{name}.exe"),
            Self::MacOs | Self::Linux => name.to_owned(),
        }
    }
}

/// What the OS says of the place an install is in, asked through this so a test poses it.
pub(crate) trait InstallFacts {
    fn exists(&self, path: &Path) -> bool;
    /// The user's temporary directories, as the OS names them.
    fn temporary(&self) -> Vec<PathBuf>;
    fn home(&self) -> Option<PathBuf>;
    /// Where Cargo installs binaries, `$CARGO_HOME/bin` where it is set.
    fn cargo_bin(&self) -> Option<PathBuf>;
    /// Whether this process may make a file in `directory`, by making one.
    fn can_write(&self, directory: &Path) -> bool;
    /// Whether `path` is on a mounted disk image, which does not last.
    fn on_disk_image(&self, path: &Path) -> bool;
    /// Whether this process runs in a Flatpak sandbox.
    fn in_flatpak(&self) -> bool;
}

/// The facts as this machine's OS gives them.
pub(crate) struct OsFacts;

impl InstallFacts for OsFacts {
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn temporary(&self) -> Vec<PathBuf> {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut temporary = vec![std::env::temp_dir()];
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            temporary.push(PathBuf::from(root).join("Temp"));
        }
        temporary
    }

    fn home(&self) -> Option<PathBuf> {
        dirs::home_dir()
    }

    fn cargo_bin(&self) -> Option<PathBuf> {
        std::env::var_os("CARGO_HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".cargo")))
            .map(|home| home.join("bin"))
    }

    fn can_write(&self, directory: &Path) -> bool {
        let probe = directory.join(format!(
            ".shaman-write-probe-{}",
            uuid::Uuid::new_v4().simple()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }

    fn on_disk_image(&self, path: &Path) -> bool {
        #[cfg(target_os = "macos")]
        {
            // A disk image a reader opened mounts read-only beneath `/Volumes`; one written to stands as a disk
            // like any other, and lasts as long.
            use std::os::unix::ffi::OsStrExt;
            if !path.starts_with("/Volumes") {
                return false;
            }
            let Ok(text) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                return false;
            };
            let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
            // SAFETY: `text` is NUL-terminated and `stat` is room for the one `statfs` fills.
            if unsafe { libc::statfs(text.as_ptr(), stat.as_mut_ptr()) } != 0 {
                return false;
            }
            // SAFETY: `statfs` succeeded, so it filled `stat`.
            let stat = unsafe { stat.assume_init() };
            stat.f_flags & (libc::MNT_RDONLY as u32) != 0
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            false
        }
    }

    fn in_flatpak(&self) -> bool {
        Path::new("/.flatpak-info").exists()
    }
}

/// What an executable at the canonical path `exe` is installed as on `platform`, and the path an update replaces:
/// the desktop app where `exe` is the `shaman` it carries, and a bare `shaman` otherwise.
///
/// On macOS the app carries `shaman` at `<bundle>.app/Contents/Helpers/shaman` beside `Contents/MacOS/shaman-desktop`,
/// and the bundle is what is replaced. On Windows and Linux the app's executable stands beside `shaman` in one
/// directory, which is what is replaced.
pub(crate) fn classify(
    exe: &Path,
    platform: Platform,
    facts: &dyn InstallFacts,
) -> (InstallKind, PathBuf) {
    let parent = exe.parent();
    match platform {
        Platform::MacOs => {
            let bundle = parent
                .filter(|helpers| helpers.file_name().is_some_and(|name| name == "Helpers"))
                .and_then(Path::parent)
                .filter(|contents| contents.file_name().is_some_and(|name| name == "Contents"))
                .and_then(Path::parent)
                .filter(|bundle| {
                    bundle
                        .extension()
                        .is_some_and(|extension| extension == "app")
                });
            if let Some(bundle) = bundle
                && facts.exists(&bundle.join("Contents/MacOS/shaman-desktop"))
            {
                return (InstallKind::Desktop, bundle.to_path_buf());
            }
        }
        Platform::Windows | Platform::Linux => {
            if let Some(directory) = parent
                && facts.exists(&directory.join(platform.exe("shaman-desktop")))
            {
                return (InstallKind::Desktop, directory.to_path_buf());
            }
        }
    }
    (InstallKind::Bare, exe.to_path_buf())
}

/// The `shaman` an install of `kind` at `install_path` runs on `platform`: the install itself where it is a bare
/// `shaman`, the one the desktop app carries otherwise.
pub(crate) fn installed_shaman(
    kind: InstallKind,
    install_path: &Path,
    platform: Platform,
) -> PathBuf {
    match (kind, platform) {
        (InstallKind::Bare, _) => install_path.to_path_buf(),
        (InstallKind::Desktop, Platform::MacOs) => install_path.join("Contents/Helpers/shaman"),
        (InstallKind::Desktop, _) => install_path.join(platform.exe("shaman")),
    }
}

/// The desktop app of an install of `kind` at `install_path` on `platform`, where it has one: the executable that
/// runs as the app, and what is opened to start it — the bundle on macOS, the executable elsewhere.
pub(crate) fn installed_desktop(
    kind: InstallKind,
    install_path: &Path,
    platform: Platform,
) -> Option<(PathBuf, PathBuf)> {
    match (kind, platform) {
        (InstallKind::Bare, _) => None,
        (InstallKind::Desktop, Platform::MacOs) => Some((
            install_path.join("Contents/MacOS/shaman-desktop"),
            install_path.to_path_buf(),
        )),
        (InstallKind::Desktop, _) => {
            let exe = install_path.join(platform.exe("shaman-desktop"));
            Some((exe.clone(), exe))
        }
    }
}

/// The directory an update of `target`, of `kind`, writes in: beside a bare `shaman` or a macOS app bundle, which
/// are swapped for their replacements there, and in the directory a Windows or Linux desktop install is, whose files
/// are each swapped in place.
pub(crate) fn written_directory(target: &Path, kind: InstallKind, platform: Platform) -> PathBuf {
    match (kind, platform) {
        (InstallKind::Desktop, Platform::Windows | Platform::Linux) => target.to_path_buf(),
        _ => target
            .parent()
            .map_or_else(|| target.to_path_buf(), Path::to_path_buf),
    }
}

/// Whether the install at `target`, of `kind`, may update itself, for a build that is an `official` release.
pub(crate) fn eligibility(
    target: &Path,
    kind: InstallKind,
    official: bool,
    platform: Platform,
    facts: &dyn InstallFacts,
) -> UpdateEligibility {
    if !official {
        return UpdateEligibility::DevBuild;
    }
    if does_not_last(target, platform, facts) {
        return UpdateEligibility::NonLastingPath;
    }
    let directory = written_directory(target, kind, platform);
    let writable = facts.can_write(&directory);
    if let Some(manager) = external_manager(target, platform, facts, writable) {
        return UpdateEligibility::ExternallyManaged { manager };
    }
    if !writable {
        return UpdateEligibility::NotWritable { directory };
    }
    UpdateEligibility::Eligible
}

/// Whether `target` is somewhere that does not last: a temporary directory, the user's own or one every Unix keeps,
/// or a mounted disk image.
fn does_not_last(target: &Path, platform: Platform, facts: &dyn InstallFacts) -> bool {
    let ignore_case = platform.ignores_case();
    let home = facts.home();
    // A temporary directory holding the user's home is one the OS fell back on, not a temporary one.
    let own = facts.temporary().into_iter().filter(|folder| {
        !home
            .as_deref()
            .is_some_and(|home| within_temporary(home, folder, ignore_case))
    });
    let fixed = match platform {
        Platform::Windows => Vec::new(),
        Platform::MacOs | Platform::Linux => {
            TEMPORARY_DIRECTORIES.iter().map(PathBuf::from).collect()
        }
    };
    own.chain(fixed)
        .any(|folder| within_temporary(target, &folder, ignore_case))
        || facts.on_disk_image(target)
}

/// The package manager that owns `target`, if one does, `writable` saying whether its user may write where it is.
fn external_manager(
    target: &Path,
    platform: Platform,
    facts: &dyn InstallFacts,
    writable: bool,
) -> Option<ExternalManager> {
    let ignore_case = platform.ignores_case();
    let names: Vec<String> = target
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .map(|name| {
            if ignore_case {
                name.to_lowercase()
            } else {
                name
            }
        })
        .collect();
    // Names are compared as this platform's disks compare them, so the needle is cased as the names were.
    let has = |name: &str| {
        let name = if ignore_case {
            name.to_lowercase()
        } else {
            name.to_owned()
        };
        names.contains(&name)
    };
    let has_run = |run: &[&str]| names.windows(run.len()).any(|window| window == run);
    let under = |root: &str| within_temporary(target, Path::new(root), ignore_case);
    if let Some(cargo_bin) = facts.cargo_bin()
        && within_temporary(target, &cargo_bin, ignore_case)
    {
        return Some(ExternalManager::Cargo);
    }
    match platform {
        Platform::Windows => {
            if has_run(&["scoop", "apps"]) {
                return Some(ExternalManager::Scoop);
            }
            if has("program files")
                || has("program files (x86)")
                || has("windowsapps")
                || has_run(&["winget", "packages"])
            {
                return Some(ExternalManager::Winget);
            }
            None
        }
        Platform::MacOs | Platform::Linux => {
            if has_run(&["nix", "store"]) {
                return Some(ExternalManager::Nix);
            }
            if under("/snap") {
                return Some(ExternalManager::Snap);
            }
            if facts.in_flatpak() || under("/app") {
                return Some(ExternalManager::Flatpak);
            }
            if has("Cellar")
                || has("Caskroom")
                || under("/opt/homebrew")
                || under("/home/linuxbrew/.linuxbrew")
            {
                return Some(ExternalManager::Homebrew);
            }
            let system = [
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
                "/usr/lib",
                "/usr/libexec",
            ]
            .iter()
            .any(|root| under(root));
            if system || (!writable && under("/usr/local")) {
                return Some(ExternalManager::SystemPrefix);
            }
            None
        }
    }
}

/// Classifies this executable: what it is installed as, where, and whether it may update itself.
pub(crate) fn this_install(official: bool) -> InstallTarget {
    let exe = std::env::current_exe()
        .and_then(|exe| dunce::canonicalize(&exe).or(Ok(exe)))
        .unwrap_or_default();
    let platform = Platform::this();
    let (kind, path) = classify(&exe, platform, &OsFacts);
    let eligibility = eligibility(&path, kind, official, platform, &OsFacts);
    InstallTarget {
        kind,
        path,
        eligibility,
    }
}

/// What a reader of an install with `eligibility` is told to upgrade it by, where it may not update itself; `None`
/// where it may, or where it asks nothing of the network at all.
pub(crate) fn guidance_for(
    eligibility: &UpdateEligibility,
    release_url: &str,
) -> Option<ManualGuidance> {
    let guidance = |reason, message: &str, command: Option<&str>| ManualGuidance {
        reason,
        message: message.to_owned(),
        suggested_command: command.map(str::to_owned),
        release_url: Some(release_url.to_owned()),
    };
    let managed = ManualReason::ExternallyManaged;
    match eligibility {
        UpdateEligibility::Eligible
        | UpdateEligibility::DevBuild
        | UpdateEligibility::NonLastingPath => None,
        UpdateEligibility::ExternallyManaged { manager } => Some(match manager {
            ExternalManager::Cargo => guidance(
                managed,
                "Installed via Cargo. Upgrade with cargo install, or switch to the official installer.",
                None,
            ),
            ExternalManager::Homebrew => guidance(
                managed,
                "Installed via Homebrew. Upgrade with Homebrew (e.g., brew upgrade).",
                Some("brew upgrade"),
            ),
            ExternalManager::Nix => guidance(
                managed,
                "Installed via Nix. Update your Nix flake or channel and rebuild.",
                None,
            ),
            ExternalManager::Snap => guidance(
                managed,
                "Installed via Snap. Run: snap refresh shaman",
                Some("snap refresh shaman"),
            ),
            ExternalManager::Flatpak => guidance(
                managed,
                "Installed via Flatpak. Run: flatpak update ai.shaman.desktop",
                Some("flatpak update ai.shaman.desktop"),
            ),
            ExternalManager::Scoop => guidance(
                managed,
                "Installed via Scoop. Run: scoop update shaman",
                Some("scoop update shaman"),
            ),
            ExternalManager::Winget | ExternalManager::SystemPrefix => guidance(
                managed,
                "Installed in a system directory. Upgrade with your package manager or re-run the installer.",
                None,
            ),
        }),
        UpdateEligibility::NotWritable { directory } => Some(guidance(
            ManualReason::NotWritable,
            &format!(
                "Cannot write to {} without elevated permissions. Re-run the installer with write access or \
                 download from {release_url}.",
                directory.display()
            ),
            None,
        )),
    }
}

/// What a reader is told of the release `target` that needs a newer installer than this build's updater.
pub(crate) fn updater_too_old(
    target: &str,
    release_url: &str,
    platform: Platform,
) -> ManualGuidance {
    let command = match platform {
        Platform::Windows => INSTALL_PS1,
        Platform::MacOs | Platform::Linux => INSTALL_SH,
    };
    ManualGuidance {
        reason: ManualReason::UpdaterTooOld,
        message: format!("Shaman {target} requires a newer installer. Run: {command}"),
        suggested_command: Some(command.to_owned()),
        release_url: Some(release_url.to_owned()),
    }
}

/// What a reader is told of the release `target` that carries no build of this install, of `kind`, for `triple`.
pub(crate) fn target_missing(
    kind: InstallKind,
    target: &str,
    triple: &str,
    release_url: &str,
) -> ManualGuidance {
    let build = match kind {
        InstallKind::Desktop => "a desktop build",
        InstallKind::Bare => "a build",
    };
    ManualGuidance {
        reason: ManualReason::TargetMissing,
        message: format!(
            "Shaman {target} does not include {build} for {triple} yet. Check {release_url}."
        ),
        suggested_command: None,
        release_url: Some(release_url.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Facts a test poses: which paths exist, the user's temporary directories and home, Cargo's bin, the
    /// directories this process may write, and the disk images mounted.
    #[derive(Default)]
    struct Posed {
        existing: HashSet<PathBuf>,
        temporary: Vec<PathBuf>,
        home: Option<PathBuf>,
        cargo_bin: Option<PathBuf>,
        writable: HashSet<PathBuf>,
        disk_images: Vec<PathBuf>,
        flatpak: bool,
    }

    impl InstallFacts for Posed {
        fn exists(&self, path: &Path) -> bool {
            self.existing.contains(path)
        }
        fn temporary(&self) -> Vec<PathBuf> {
            self.temporary.clone()
        }
        fn home(&self) -> Option<PathBuf> {
            self.home.clone()
        }
        fn cargo_bin(&self) -> Option<PathBuf> {
            self.cargo_bin.clone()
        }
        fn can_write(&self, directory: &Path) -> bool {
            self.writable.contains(directory)
        }
        fn on_disk_image(&self, path: &Path) -> bool {
            self.disk_images.iter().any(|image| path.starts_with(image))
        }
        fn in_flatpak(&self) -> bool {
            self.flatpak
        }
    }

    fn unix_home() -> Posed {
        Posed {
            temporary: vec![PathBuf::from("/var/folders/xy/T")],
            home: Some(PathBuf::from("/Users/someone")),
            cargo_bin: Some(PathBuf::from("/Users/someone/.cargo/bin")),
            ..Posed::default()
        }
    }

    #[test]
    fn a_shaman_carried_in_a_macos_app_is_the_desktop_install_of_its_bundle() {
        let mut facts = unix_home();
        let exe = Path::new("/Applications/Shaman.app/Contents/Helpers/shaman");
        assert_eq!(
            classify(exe, Platform::MacOs, &facts),
            (InstallKind::Bare, exe.to_path_buf()),
            "a bundle with no desktop executable is no desktop install"
        );
        facts.existing.insert(PathBuf::from(
            "/Applications/Shaman.app/Contents/MacOS/shaman-desktop",
        ));
        assert_eq!(
            classify(exe, Platform::MacOs, &facts),
            (
                InstallKind::Desktop,
                PathBuf::from("/Applications/Shaman.app")
            )
        );
        let bare = Path::new("/Users/someone/.local/bin/shaman");
        assert_eq!(
            classify(bare, Platform::MacOs, &facts),
            (InstallKind::Bare, bare.to_path_buf())
        );
    }

    #[test]
    fn a_shaman_beside_the_desktop_executable_is_the_desktop_install_of_its_directory() {
        let mut facts = Posed::default();
        let linux = Path::new("/home/someone/.local/share/shaman/shaman");
        assert_eq!(
            classify(linux, Platform::Linux, &facts).0,
            InstallKind::Bare
        );
        facts.existing.insert(PathBuf::from(
            "/home/someone/.local/share/shaman/shaman-desktop",
        ));
        assert_eq!(
            classify(linux, Platform::Linux, &facts),
            (
                InstallKind::Desktop,
                PathBuf::from("/home/someone/.local/share/shaman")
            )
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_shaman_beside_the_desktop_executable_on_windows_is_the_desktop_install_of_its_directory() {
        let mut facts = Posed::default();
        let windows = Path::new(r"C:\Users\someone\AppData\Local\Shaman\shaman.exe");
        assert_eq!(
            classify(windows, Platform::Windows, &facts).0,
            InstallKind::Bare
        );
        facts.existing.insert(PathBuf::from(
            r"C:\Users\someone\AppData\Local\Shaman\shaman-desktop.exe",
        ));
        assert_eq!(
            classify(windows, Platform::Windows, &facts),
            (
                InstallKind::Desktop,
                PathBuf::from(r"C:\Users\someone\AppData\Local\Shaman")
            )
        );
    }

    #[test]
    fn a_build_that_is_no_official_release_is_a_dev_build_wherever_it_is() {
        let facts = unix_home();
        assert_eq!(
            eligibility(
                Path::new("/Users/someone/.local/bin/shaman"),
                InstallKind::Bare,
                false,
                Platform::MacOs,
                &facts
            ),
            UpdateEligibility::DevBuild
        );
    }

    #[test]
    fn an_install_somewhere_that_does_not_last_asks_nothing() {
        let mut facts = unix_home();
        facts.disk_images.push(PathBuf::from("/Volumes/Shaman"));
        for target in [
            "/Volumes/Shaman/Shaman.app",
            "/private/var/folders/xy/T/AppTranslocation/ABC/d/Shaman.app",
            "/var/folders/xy/T/shaman",
            "/tmp/shaman-v0.5.3/shaman",
        ] {
            assert_eq!(
                eligibility(
                    Path::new(target),
                    InstallKind::Bare,
                    true,
                    Platform::MacOs,
                    &facts
                ),
                UpdateEligibility::NonLastingPath,
                "{target}"
            );
        }
    }

    #[test]
    fn a_writable_install_of_the_users_own_is_eligible() {
        let mut facts = unix_home();
        facts
            .writable
            .insert(PathBuf::from("/Users/someone/.local/bin"));
        facts.writable.insert(PathBuf::from("/Applications"));
        assert_eq!(
            eligibility(
                Path::new("/Users/someone/.local/bin/shaman"),
                InstallKind::Bare,
                true,
                Platform::MacOs,
                &facts
            ),
            UpdateEligibility::Eligible
        );
        assert_eq!(
            eligibility(
                Path::new("/Applications/Shaman.app"),
                InstallKind::Desktop,
                true,
                Platform::MacOs,
                &facts
            ),
            UpdateEligibility::Eligible,
            "a bundle is replaced beside itself"
        );
    }

    #[test]
    fn an_install_its_user_cannot_write_is_named_by_the_directory_written() {
        let facts = Posed::default();
        assert_eq!(
            eligibility(
                Path::new("/opt/shaman"),
                InstallKind::Desktop,
                true,
                Platform::Linux,
                &facts
            ),
            UpdateEligibility::NotWritable {
                directory: PathBuf::from("/opt/shaman")
            },
            "a Linux desktop install's own directory is written"
        );
    }

    #[test]
    fn a_package_managers_install_is_left_to_it() {
        let mut facts = unix_home();
        facts
            .writable
            .insert(PathBuf::from("/Users/someone/.cargo/bin"));
        facts
            .writable
            .insert(PathBuf::from("/opt/homebrew/Cellar/shaman/0.5.3/bin"));
        facts.writable.insert(PathBuf::from("/usr/local/bin"));
        let posed = |target: &str, platform: Platform, facts: &Posed| {
            eligibility(Path::new(target), InstallKind::Bare, true, platform, facts)
        };
        let managed = |manager| UpdateEligibility::ExternallyManaged { manager };
        assert_eq!(
            posed("/Users/someone/.cargo/bin/shaman", Platform::MacOs, &facts),
            managed(ExternalManager::Cargo)
        );
        assert_eq!(
            posed(
                "/opt/homebrew/Cellar/shaman/0.5.3/bin/shaman",
                Platform::MacOs,
                &facts
            ),
            managed(ExternalManager::Homebrew)
        );
        assert_eq!(
            posed(
                "/usr/local/Cellar/shaman/0.5.3/bin/shaman",
                Platform::MacOs,
                &facts
            ),
            managed(ExternalManager::Homebrew),
            "Homebrew on an Intel Mac keeps its Cellar beneath /usr/local"
        );
        assert_eq!(
            posed(
                "/home/linuxbrew/.linuxbrew/Cellar/shaman/0.5.3/bin/shaman",
                Platform::Linux,
                &facts
            ),
            managed(ExternalManager::Homebrew)
        );
        assert_eq!(
            posed(
                "/nix/store/abc-shaman-0.5.3/bin/shaman",
                Platform::Linux,
                &facts
            ),
            managed(ExternalManager::Nix)
        );
        assert_eq!(
            posed("/snap/shaman/42/bin/shaman", Platform::Linux, &facts),
            managed(ExternalManager::Snap)
        );
        assert_eq!(
            posed("/usr/bin/shaman", Platform::Linux, &facts),
            managed(ExternalManager::SystemPrefix)
        );
        assert_eq!(
            posed("/usr/local/bin/shaman", Platform::Linux, &facts),
            UpdateEligibility::Eligible,
            "/usr/local/bin is the user's where they may write it"
        );
        facts.writable.remove(Path::new("/usr/local/bin"));
        assert_eq!(
            posed("/usr/local/bin/shaman", Platform::Linux, &facts),
            managed(ExternalManager::SystemPrefix)
        );
        facts.flatpak = true;
        assert_eq!(
            posed("/home/someone/bin/shaman", Platform::Linux, &facts),
            managed(ExternalManager::Flatpak)
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_package_managers_install_is_left_to_it() {
        let mut windows = Posed::default();
        windows
            .writable
            .insert(PathBuf::from(r"C:\Users\someone\scoop\apps\shaman\current"));
        let posed = |target: &str| {
            eligibility(
                Path::new(target),
                InstallKind::Bare,
                true,
                Platform::Windows,
                &windows,
            )
        };
        let managed = |manager| UpdateEligibility::ExternallyManaged { manager };
        assert_eq!(
            posed(r"C:\Users\someone\scoop\apps\shaman\current\shaman.exe"),
            managed(ExternalManager::Scoop)
        );
        assert_eq!(
            posed(r"C:\Program Files\Shaman\shaman.exe"),
            managed(ExternalManager::Winget)
        );
    }

    #[test]
    fn every_manual_install_is_told_how_to_upgrade_and_an_eligible_one_is_not() {
        let url = "https://github.com/jake-tucker/shaman/releases/tag/v0.5.3";
        assert_eq!(guidance_for(&UpdateEligibility::Eligible, url), None);
        assert_eq!(guidance_for(&UpdateEligibility::DevBuild, url), None);
        let homebrew = guidance_for(
            &UpdateEligibility::ExternallyManaged {
                manager: ExternalManager::Homebrew,
            },
            url,
        )
        .unwrap();
        assert_eq!(homebrew.reason, ManualReason::ExternallyManaged);
        assert_eq!(
            homebrew.message,
            "Installed via Homebrew. Upgrade with Homebrew (e.g., brew upgrade)."
        );
        assert_eq!(homebrew.release_url.as_deref(), Some(url));
        let not_writable = guidance_for(
            &UpdateEligibility::NotWritable {
                directory: PathBuf::from("/opt/shaman"),
            },
            url,
        )
        .unwrap();
        assert_eq!(not_writable.reason, ManualReason::NotWritable);
        assert!(not_writable.message.contains("/opt/shaman"));
        assert!(not_writable.message.contains(url));
        let too_old = updater_too_old("0.9.0", url, Platform::Linux);
        assert_eq!(too_old.suggested_command.as_deref(), Some(INSTALL_SH));
        assert_eq!(
            updater_too_old("0.9.0", url, Platform::Windows)
                .suggested_command
                .as_deref(),
            Some(INSTALL_PS1)
        );
        let missing = target_missing(InstallKind::Desktop, "0.9.0", "aarch64-apple-darwin", url);
        assert_eq!(missing.reason, ManualReason::TargetMissing);
        assert_eq!(
            missing.message,
            format!(
                "Shaman 0.9.0 does not include a desktop build for aarch64-apple-darwin yet. Check {url}."
            )
        );
        let bare = target_missing(
            InstallKind::Bare,
            "0.9.0",
            "riscv64gc-unknown-linux-gnu",
            url,
        );
        assert_eq!(
            bare.message,
            format!(
                "Shaman 0.9.0 does not include a build for riscv64gc-unknown-linux-gnu yet. Check {url}."
            )
        );
    }

    #[test]
    fn a_real_probe_writes_where_it_may_and_leaves_nothing_behind() {
        let directory = tempfile::tempdir().unwrap();
        assert!(OsFacts.can_write(directory.path()));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        assert!(!OsFacts.can_write(&directory.path().join("missing")));
    }
}
