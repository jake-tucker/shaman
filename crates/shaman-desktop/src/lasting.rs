//! Whether the path the app runs from lasts: an app opened from a mounted disk image, from where macOS translocated a
//! download, or from a temporary folder, does nothing at all, not even attaching to a Server already running, since
//! a Server it started would name a `shaman` that is soon gone, and a crash would leave it nothing to recover from.
//!
//! Only where the app is matters, and never what a directory is named: a Windows zip unpacked to
//! `shaman-v0.4.2-x86_64-pc-windows-msvc` lasts as well as any folder of its user's. Which folders do not last is the
//! rule `shaman server install` weighs a path by too, kept once in `shaman_managed_client::temporary`. What the OS
//! says of a path, its user's temporary directory and home, where a path resolves to, and whether it lies on a disk
//! image, comes through [`Paths`], so every platform's answer is tested on every machine with its paths posed.

use std::path::{Path, PathBuf};

use shaman_managed_client::temporary::{TEMPORARY_DIRECTORIES, within};

use crate::os::Paths;
use crate::platform::Platform;

/// Why the path the app runs from does not last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unlasting {
    /// It is on a mounted disk image, on macOS.
    DiskImage,
    /// It is in this temporary folder, as it resolves: a Mac's translocated download among them, which macOS puts
    /// under `/private/var/folders`.
    Temporary(PathBuf),
}

/// Why the app whose executable is `executable` does not last where it is on `platform`, as `paths` say, or None where
/// it lasts.
///
/// Both the executable and each temporary folder are compared as they resolve, through links and other spellings of
/// one folder (Windows' short names: `%TEMP%` is often `C:\Users\RUNNER~1\…`), and as named. A temporary
/// directory that holds the user's home is one the OS fell back to for want of one (Windows with neither `TMP` nor
/// `TEMP` set), not a temporary one, and holds nothing here. Where macOS cannot say whether a path lies on a disk
/// image, it is taken to last: the safe answer for an installed app, which a question that failed must not refuse.
pub(crate) fn unlasting(
    executable: &Path,
    platform: Platform,
    paths: &dyn Paths,
) -> Option<Unlasting> {
    // A Mac's disk and Windows' compare names whatever their case.
    let ignore_case = platform != Platform::Linux;
    let executable = paths.resolved(executable);
    let home = paths.home().map(|home| paths.resolved(&home));
    let holds_home = |folder: &Path| {
        home.as_deref()
            .is_some_and(|home| within(home, folder, ignore_case))
    };
    let own = paths
        .temporary()
        .into_iter()
        .filter(|folder| !holds_home(folder) && !holds_home(&paths.resolved(folder)));
    let fixed = TEMPORARY_DIRECTORIES.iter().map(PathBuf::from);
    for named in own.chain(fixed) {
        let resolved = paths.resolved(&named);
        if within(&executable, &resolved, ignore_case) || within(&executable, &named, ignore_case) {
            // Named as it resolves, and without the separator Windows' temporary directory ends in.
            return Some(Unlasting::Temporary(resolved.components().collect()));
        }
    }
    (platform == Platform::Mac && paths.on_disk_image(&executable) == Some(true))
        .then_some(Unlasting::DiskImage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::absolute_root;

    /// Paths as a test poses them: the user's temporary directories and home as the OS names them, the spellings
    /// that resolve to another (`from`, `to`), the disk images mounted, and whether macOS answers about volumes.
    struct Posed {
        temporary: Vec<PathBuf>,
        home: Option<PathBuf>,
        resolves: Vec<(PathBuf, PathBuf)>,
        images: Vec<PathBuf>,
        answers: bool,
    }

    impl Posed {
        fn temporary(temporary: impl IntoIterator<Item = PathBuf>) -> Posed {
            Posed {
                temporary: temporary.into_iter().collect(),
                home: None,
                resolves: Vec::new(),
                images: Vec::new(),
                answers: true,
            }
        }
    }

    impl Paths for Posed {
        fn temporary(&self) -> Vec<PathBuf> {
            self.temporary.clone()
        }

        fn home(&self) -> Option<PathBuf> {
            self.home.clone()
        }

        fn resolved(&self, path: &Path) -> PathBuf {
            self.resolves
                .iter()
                .find_map(|(from, to)| Some(to.join(path.strip_prefix(from).ok()?)))
                .unwrap_or_else(|| path.to_owned())
        }

        fn on_disk_image(&self, path: &Path) -> Option<bool> {
            self.answers
                .then(|| self.images.iter().any(|image| path.starts_with(image)))
        }
    }

    /// A Mac whose `$TMPDIR` is where macOS puts one, under `/var/folders`, a link into `/private`, with Shaman's
    /// disk image mounted.
    fn mac() -> Posed {
        Posed {
            home: Some(PathBuf::from("/Users/jo")),
            resolves: ["/var", "/tmp"]
                .map(|link| (PathBuf::from(link), Path::new("/private").join(&link[1..])))
                .into(),
            images: vec![PathBuf::from("/Volumes/Shaman")],
            ..Posed::temporary([PathBuf::from(
                "/var/folders/h8/0f01fyr1509bx1f4qm08px7r0000gn/T/",
            )])
        }
    }

    /// The executable in a bundle at `bundle`.
    fn in_bundle(bundle: &str) -> PathBuf {
        Path::new(bundle).join("Contents/MacOS/shaman-desktop")
    }

    #[test]
    fn a_mac_app_in_applications_lasts() {
        for bundle in [
            "/Applications/Shaman.app",
            "/Users/jo/Applications/Shaman.app",
            "/Applications/Shaman 0.4.2.app",
            "/Users/jo/Downloads/shaman-v0.4.2-aarch64-apple-darwin/Shaman.app",
            // An external drive, which is no disk image.
            "/Volumes/Work/Applications/Shaman.app",
        ] {
            assert_eq!(
                unlasting(&in_bundle(bundle), Platform::Mac, &mac()),
                None,
                "{bundle}"
            );
        }
    }

    #[test]
    fn a_mounted_disk_image_is_told_from_a_lasting_path() {
        let image = in_bundle("/Volumes/Shaman/Shaman.app");
        assert_eq!(
            unlasting(&image, Platform::Mac, &mac()),
            Some(Unlasting::DiskImage)
        );
        assert_eq!(
            unlasting(
                &in_bundle("/Applications/Shaman.app"),
                Platform::Mac,
                &mac()
            ),
            None
        );
        // Only a Mac mounts one an app is opened from.
        assert_eq!(unlasting(&image, Platform::Linux, &mac()), None);
    }

    #[test]
    fn where_macos_cannot_say_whether_a_path_is_on_a_disk_image_it_lasts() {
        let unanswered = Posed {
            answers: false,
            ..mac()
        };
        assert_eq!(
            unlasting(
                &in_bundle("/Volumes/Shaman/Shaman.app"),
                Platform::Mac,
                &unanswered
            ),
            None
        );
    }

    #[test]
    fn a_translocated_download_is_temporary() {
        let translocated = in_bundle(
            "/private/var/folders/h8/0f01fyr1509bx1f4qm08px7r0000gn/T/AppTranslocation/\
             3A1B7C2E-9F4D-4E7A-8B21-0C6D5E4F3A2B/d/Shaman.app",
        );
        assert_eq!(
            unlasting(&translocated, Platform::Mac, &mac()),
            Some(Unlasting::Temporary(PathBuf::from(
                "/private/var/folders/h8/0f01fyr1509bx1f4qm08px7r0000gn/T"
            )))
        );
        // However the OS names its user's temporary directory, or names none.
        let none = Posed {
            temporary: Vec::new(),
            ..mac()
        };
        assert_eq!(
            unlasting(&translocated, Platform::Mac, &none),
            Some(Unlasting::Temporary(PathBuf::from("/private/var/folders")))
        );
    }

    #[test]
    fn a_mac_app_unpacked_to_tmp_is_temporary_and_tmpfiles_is_not() {
        for bundle in ["/tmp/Shaman.app", "/private/tmp/x/Shaman.app"] {
            assert_eq!(
                unlasting(&in_bundle(bundle), Platform::Mac, &mac()),
                Some(Unlasting::Temporary(PathBuf::from("/private/tmp"))),
                "{bundle}"
            );
        }
        assert_eq!(
            unlasting(&in_bundle("/tmpfiles/Shaman.app"), Platform::Mac, &mac()),
            None
        );
    }

    #[test]
    fn a_macs_names_are_compared_whatever_their_case() {
        assert!(unlasting(&in_bundle("/Private/Tmp/Shaman.app"), Platform::Mac, &mac()).is_some());
    }

    /// A Windows machine's temporary directory, rooted as the platform the test runs on roots a path, and the user's
    /// home, which holds it.
    fn windows() -> (Posed, PathBuf) {
        let temp = absolute_root().join("AppData").join("Local").join("Temp");
        let posed = Posed {
            home: Some(absolute_root()),
            ..Posed::temporary([temp.clone()])
        };
        (posed, temp)
    }

    #[test]
    fn a_windows_app_in_its_folder_lasts_however_the_folder_is_named() {
        let (paths, _) = windows();
        for folder in [
            absolute_root().join("AppData").join("Local").join("Shaman"),
            absolute_root()
                .join("Downloads")
                .join("shaman-v0.4.2-x86_64-pc-windows-msvc"),
            absolute_root().join("Tools").join("shaman-0.4.2"),
        ] {
            let executable = folder.join("shaman-desktop.exe");
            assert_eq!(
                unlasting(&executable, Platform::Windows, &paths),
                None,
                "{executable:?}"
            );
        }
    }

    #[test]
    fn a_windows_app_opened_from_inside_its_zip_is_temporary() {
        // Explorer runs an executable inside a zip from a copy it unpacks to the user's temporary folder.
        let (paths, temp) = windows();
        let executable = temp
            .join("Temp1_shaman-v0.4.2-x86_64-pc-windows-msvc.zip")
            .join("shaman-desktop.exe");
        assert_eq!(
            unlasting(&executable, Platform::Windows, &paths),
            Some(Unlasting::Temporary(temp.clone()))
        );
        // Windows names a folder whatever its case.
        let shouted =
            PathBuf::from(temp.to_string_lossy().to_uppercase()).join("shaman-desktop.exe");
        assert_eq!(
            unlasting(&shouted, Platform::Windows, &paths),
            Some(Unlasting::Temporary(temp))
        );
    }

    #[test]
    fn a_windows_temporary_folder_named_by_its_short_name_holds_an_app_named_by_its_long_one() {
        let (_, long) = windows();
        let short = absolute_root()
            .parent()
            .unwrap()
            .join("SOMEON~1")
            .join("AppData")
            .join("Local")
            .join("Temp");
        let paths = Posed {
            home: Some(absolute_root()),
            resolves: vec![(short.clone(), long.clone())],
            ..Posed::temporary([short])
        };
        let executable = long.join("sd").join("shaman-desktop.exe");
        assert_eq!(
            unlasting(&executable, Platform::Windows, &paths),
            Some(Unlasting::Temporary(long))
        );
    }

    #[test]
    fn a_temporary_folder_is_named_without_the_separator_it_ends_in() {
        let (_, temp) = windows();
        let mut named = temp.clone().into_os_string();
        named.push(std::path::MAIN_SEPARATOR_STR);
        let paths = Posed::temporary([PathBuf::from(named)]);
        let executable = temp.join("shaman-desktop.exe");
        let Some(Unlasting::Temporary(folder)) = unlasting(&executable, Platform::Windows, &paths)
        else {
            panic!("temporary");
        };
        assert!(
            !folder
                .to_string_lossy()
                .ends_with(std::path::MAIN_SEPARATOR),
            "{folder:?}"
        );
    }

    #[test]
    fn a_windows_app_is_never_on_a_disk_image() {
        let paths = Posed {
            images: vec![absolute_root()],
            ..Posed::temporary([])
        };
        let executable = absolute_root().join("shaman-desktop.exe");
        assert_eq!(unlasting(&executable, Platform::Windows, &paths), None);
    }

    fn linux() -> Posed {
        Posed {
            home: Some(PathBuf::from("/home/jo")),
            ..Posed::temporary([PathBuf::from("/tmp")])
        }
    }

    #[test]
    fn a_linux_app_in_its_folder_lasts_however_the_folder_is_named() {
        for executable in [
            "/home/jo/.local/lib/shaman/shaman-desktop",
            "/home/jo/Downloads/shaman-v0.4.2-x86_64-unknown-linux-gnu/shaman-desktop",
            "/opt/shaman-0.4.2/shaman-desktop",
            "/home/jo/tmp/shaman-desktop",
            // A network share GVfs mounts for its user.
            "/run/user/1000/gvfs/smb-share:server=nas,share=apps/shaman/shaman-desktop",
        ] {
            assert_eq!(
                unlasting(Path::new(executable), Platform::Linux, &linux()),
                None,
                "{executable}"
            );
        }
    }

    #[test]
    fn a_linux_app_in_a_folder_that_is_emptied_or_cleaned_is_temporary() {
        for (executable, folder) in [
            ("/tmp/shaman/shaman-desktop", "/tmp"),
            ("/var/tmp/shaman/shaman-desktop", "/var/tmp"),
            ("/dev/shm/shaman/shaman-desktop", "/dev/shm"),
        ] {
            assert_eq!(
                unlasting(Path::new(executable), Platform::Linux, &linux()),
                Some(Unlasting::Temporary(PathBuf::from(folder))),
                "{executable}"
            );
        }
        let elsewhere = Posed::temporary([PathBuf::from("/scratch/jo")]);
        assert_eq!(
            unlasting(
                Path::new("/scratch/jo/x/shaman-desktop"),
                Platform::Linux,
                &elsewhere
            ),
            Some(Unlasting::Temporary(PathBuf::from("/scratch/jo")))
        );
        // Linux tells names apart by their case.
        assert_eq!(
            unlasting(Path::new("/TMP/shaman-desktop"), Platform::Linux, &linux()),
            None
        );
    }

    #[test]
    fn a_temporary_directory_the_os_fell_back_to_holds_nothing() {
        let installed = absolute_root()
            .join("AppData")
            .join("Local")
            .join("Shaman")
            .join("shaman-desktop.exe");
        let root = absolute_root().ancestors().last().unwrap().to_owned();
        for fallen_back in [absolute_root(), root, PathBuf::new()] {
            let paths = Posed {
                home: Some(absolute_root()),
                ..Posed::temporary([fallen_back.clone()])
            };
            for platform in Platform::ALL {
                assert_eq!(
                    unlasting(&installed, platform, &paths),
                    None,
                    "{} with {fallen_back:?}",
                    platform.name()
                );
            }
        }
    }

    /// The test executable: where Cargo built it, which is never on a disk image, or a RAM disk's, as
    /// `scripts/test-on-ramdisk.sh` puts `TMPDIR` on one.
    #[cfg(target_os = "macos")]
    fn own_disk() -> PathBuf {
        std::env::current_exe().unwrap()
    }

    /// The OS's own answer on a Mac, against a disk image this test makes and mounts.
    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_tells_a_mounted_disk_image_from_its_own_disk() {
        use crate::os::OsPaths;
        use std::process::Command;

        /// The image mounted at `0`, detached however the test ends: forced, which takes a fraction of the seconds a
        /// detach left to settle does.
        struct Mounted(PathBuf);
        impl Drop for Mounted {
            fn drop(&mut self) {
                let _ = Command::new("hdiutil")
                    .args(["detach", "-force", "-quiet"])
                    .arg(&self.0)
                    .status();
            }
        }

        let scratch = tempfile::tempdir().unwrap();
        // A blank image, which hdiutil makes in a second where one made from a folder takes several.
        let image = scratch.path().join("probe.dmg");
        let created = Command::new("hdiutil")
            .args(["create", "-quiet", "-size", "1m", "-fs", "HFS+"])
            .args(["-volname", "Shaman lasting probe"])
            .arg(&image)
            .status()
            .unwrap();
        assert!(created.success(), "hdiutil made no image");
        let mount = scratch.path().join("mounted");
        std::fs::create_dir(&mount).unwrap();
        let attached = Command::new("hdiutil")
            .args(["attach", "-quiet", "-nobrowse", "-mountpoint"])
            .arg(&mount)
            .arg(&image)
            .status()
            .unwrap();
        assert!(attached.success(), "hdiutil mounted no image");
        let mounted = Mounted(mount);
        std::fs::write(mounted.0.join("shaman-desktop"), b"").unwrap();

        let paths = OsPaths;
        assert_eq!(
            paths.on_disk_image(&mounted.0.join("shaman-desktop")),
            Some(true)
        );
        assert_eq!(paths.on_disk_image(&mounted.0), Some(true));
        // Answered, and not merely unanswered: a firmlinked folder of the system's data volume among them.
        assert_eq!(paths.on_disk_image(&own_disk()), Some(false));
        assert_eq!(paths.on_disk_image(Path::new("/Applications")), Some(false));
        assert_eq!(paths.on_disk_image(&own_disk().join("nothing-here")), None);
    }

    #[test]
    fn this_machines_temporary_directory_is_temporary() {
        use crate::os::OsPaths;
        let temporary = std::env::temp_dir();
        std::fs::create_dir_all(&temporary).unwrap();
        let executable = temporary.join("shaman-desktop");
        assert!(
            unlasting(&executable, Platform::current(), &OsPaths).is_some(),
            "{executable:?}"
        );
    }
}
