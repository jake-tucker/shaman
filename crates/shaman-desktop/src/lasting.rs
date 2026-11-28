//! Whether the place the app runs from lasts: an app opened from a mounted disk image, from where macOS translocated a
//! download, or from a temporary folder, does nothing at all, not even attaching to a Server already running, since
//! a Server it started would name a `shaman` that is soon gone, and a crash would leave it nothing to recover from.
//!
//! Only where the app is matters, and never what a directory is named: a Windows zip unpacked to
//! `shaman-v0.4.2-x86_64-pc-windows-msvc` lasts as well as any folder of its user's. What the OS says of a place, its
//! temporary directories and whether a path lies on a disk image, comes through [`Places`], so every platform's
//! answer is tested on every machine with its paths posed.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::os::Places;
use crate::platform::Platform;

/// Why the place the app runs from does not last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unlasting {
    /// It is on a mounted disk image, on macOS.
    DiskImage,
    /// It is in this temporary folder: a Mac's translocated download among them, which macOS puts under
    /// `/private/var/folders`.
    Temporary(PathBuf),
}

/// The folders whose contents do not last on `platform`, wherever its user's own temporary directory is. On macOS
/// `/var/folders` holds every user's temporary directory and caches, App Translocation's among them, and `/tmp` is
/// still a place an archive is unpacked to; on Linux a reboot empties `/tmp`, `/dev/shm` and `/run/user`. Windows
/// has none beyond what [`Places::temporary`] names.
fn temporary_folders(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Mac => &[
            "/tmp",
            "/private/tmp",
            "/var/tmp",
            "/private/var/tmp",
            "/var/folders",
            "/private/var/folders",
        ],
        Platform::Linux => &["/tmp", "/var/tmp", "/dev/shm", "/run/user"],
        Platform::Windows => &[],
    }
}

/// Why the app whose executable is `executable` (through any link it was launched by) does not last where it is on
/// `platform`, as `places` say, or None where it lasts.
pub(crate) fn unlasting(
    executable: &Path,
    platform: Platform,
    places: &dyn Places,
) -> Option<Unlasting> {
    let fixed = temporary_folders(platform).iter().map(PathBuf::from);
    if let Some(folder) = places
        .temporary()
        .into_iter()
        .chain(fixed)
        .find(|folder| within(executable, folder, platform))
    {
        return Some(Unlasting::Temporary(folder));
    }
    (platform == Platform::Mac && places.on_disk_image(executable)).then_some(Unlasting::DiskImage)
}

/// Whether `path` is `folder` or inside it, a component at a time, so `/tmpfiles` is not in `/tmp`. Names are told
/// apart by case only on Linux: a Mac's disk and Windows' compare names whatever their case.
fn within(path: &Path, folder: &Path, platform: Platform) -> bool {
    let name = |component: Component| -> OsString {
        let name = component.as_os_str();
        match (platform, name.to_str()) {
            (Platform::Linux, _) | (_, None) => name.to_owned(),
            (_, Some(name)) => name.to_lowercase().into(),
        }
    };
    let mut components = path.components();
    let mut folder = folder.components().peekable();
    folder.peek().is_some() && folder.all(|part| components.next().map(name) == Some(name(part)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::absolute_root;

    /// Places as a test poses them: the temporary directories it names, and the disk images mounted at `images`.
    struct Posed {
        temporary: Vec<PathBuf>,
        images: Vec<PathBuf>,
    }

    impl Places for Posed {
        fn temporary(&self) -> Vec<PathBuf> {
            self.temporary.clone()
        }

        fn on_disk_image(&self, path: &Path) -> bool {
            self.images.iter().any(|image| path.starts_with(image))
        }
    }

    /// A Mac whose `$TMPDIR` is where macOS puts one, with Shaman's disk image mounted.
    fn mac() -> Posed {
        Posed {
            temporary: vec![
                PathBuf::from("/var/folders/h8/0f01fyr1509bx1f4qm08px7r0000gn/T/"),
                PathBuf::from("/private/var/folders/h8/0f01fyr1509bx1f4qm08px7r0000gn/T"),
            ],
            images: vec![PathBuf::from("/Volumes/Shaman")],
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
        assert_eq!(
            unlasting(
                &in_bundle("/Volumes/Shaman/Shaman.app"),
                Platform::Mac,
                &mac()
            ),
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
            images: Vec::new(),
        };
        assert_eq!(
            unlasting(&translocated, Platform::Mac, &none),
            Some(Unlasting::Temporary(PathBuf::from("/private/var/folders")))
        );
    }

    #[test]
    fn a_mac_app_unpacked_to_tmp_is_temporary_and_tmpfiles_is_not() {
        assert_eq!(
            unlasting(&in_bundle("/tmp/Shaman.app"), Platform::Mac, &mac()),
            Some(Unlasting::Temporary(PathBuf::from("/tmp")))
        );
        assert_eq!(
            unlasting(
                &in_bundle("/private/tmp/x/Shaman.app"),
                Platform::Mac,
                &mac()
            ),
            Some(Unlasting::Temporary(PathBuf::from("/private/tmp")))
        );
        assert_eq!(
            unlasting(&in_bundle("/tmpfiles/Shaman.app"), Platform::Mac, &mac()),
            None
        );
    }

    #[test]
    fn a_macs_names_are_compared_whatever_their_case() {
        assert!(unlasting(&in_bundle("/Private/Tmp/Shaman.app"), Platform::Mac, &mac()).is_some());
    }

    /// A Windows machine's temporary directories, rooted as the platform the test runs on roots a path.
    fn windows() -> (Posed, PathBuf) {
        let temp = absolute_root().join("AppData").join("Local").join("Temp");
        let posed = Posed {
            temporary: vec![temp.clone()],
            images: Vec::new(),
        };
        (posed, temp)
    }

    #[test]
    fn a_windows_app_in_its_folder_lasts_however_the_folder_is_named() {
        let (places, _) = windows();
        for folder in [
            absolute_root().join("AppData").join("Local").join("Shaman"),
            absolute_root()
                .join("Downloads")
                .join("shaman-v0.4.2-x86_64-pc-windows-msvc"),
            absolute_root().join("Tools").join("shaman-0.4.2"),
        ] {
            let executable = folder.join("shaman-desktop.exe");
            assert_eq!(
                unlasting(&executable, Platform::Windows, &places),
                None,
                "{executable:?}"
            );
        }
    }

    #[test]
    fn a_windows_app_opened_from_inside_its_zip_is_temporary() {
        // Explorer runs an executable inside a zip from a copy it unpacks to the user's temporary folder.
        let (places, temp) = windows();
        let executable = temp
            .join("Temp1_shaman-v0.4.2-x86_64-pc-windows-msvc.zip")
            .join("shaman-desktop.exe");
        assert_eq!(
            unlasting(&executable, Platform::Windows, &places),
            Some(Unlasting::Temporary(temp.clone()))
        );
        // Windows names a folder whatever its case.
        let shouted =
            PathBuf::from(temp.to_string_lossy().to_uppercase()).join("shaman-desktop.exe");
        assert_eq!(
            unlasting(&shouted, Platform::Windows, &places),
            Some(Unlasting::Temporary(temp))
        );
    }

    #[test]
    fn a_windows_app_is_never_on_a_disk_image() {
        let places = Posed {
            temporary: Vec::new(),
            images: vec![absolute_root()],
        };
        let executable = absolute_root().join("shaman-desktop.exe");
        assert_eq!(unlasting(&executable, Platform::Windows, &places), None);
    }

    fn linux() -> Posed {
        Posed {
            temporary: vec![PathBuf::from("/tmp")],
            images: Vec::new(),
        }
    }

    #[test]
    fn a_linux_app_in_its_folder_lasts_however_the_folder_is_named() {
        for executable in [
            "/home/jo/.local/lib/shaman/shaman-desktop",
            "/home/jo/Downloads/shaman-v0.4.2-x86_64-unknown-linux-gnu/shaman-desktop",
            "/opt/shaman-0.4.2/shaman-desktop",
            "/home/jo/tmp/shaman-desktop",
        ] {
            assert_eq!(
                unlasting(Path::new(executable), Platform::Linux, &linux()),
                None,
                "{executable}"
            );
        }
    }

    #[test]
    fn a_linux_app_in_a_folder_a_reboot_empties_is_temporary() {
        for (executable, folder) in [
            ("/tmp/shaman/shaman-desktop", "/tmp"),
            ("/var/tmp/shaman/shaman-desktop", "/var/tmp"),
            ("/dev/shm/shaman/shaman-desktop", "/dev/shm"),
            ("/run/user/1000/shaman/shaman-desktop", "/run/user"),
        ] {
            assert_eq!(
                unlasting(Path::new(executable), Platform::Linux, &linux()),
                Some(Unlasting::Temporary(PathBuf::from(folder))),
                "{executable}"
            );
        }
        let elsewhere = Posed {
            temporary: vec![PathBuf::from("/scratch/jo")],
            images: Vec::new(),
        };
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
    fn an_empty_temporary_directory_holds_nothing() {
        let places = Posed {
            temporary: vec![PathBuf::new()],
            images: Vec::new(),
        };
        let executable = absolute_root().join("shaman-desktop");
        for platform in Platform::ALL {
            assert_eq!(
                unlasting(&executable, platform, &places),
                None,
                "{}",
                platform.name()
            );
        }
    }

    /// The OS's own answer on a Mac, against a disk image this test makes and mounts.
    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_tells_a_mounted_disk_image_from_its_own_disk() {
        use crate::os::OsPlaces;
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
        let elsewhere = scratch.path().join("shaman-desktop");
        std::fs::write(&elsewhere, b"").unwrap();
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

        let places = OsPlaces;
        assert!(places.on_disk_image(&mounted.0.join("shaman-desktop")));
        assert!(places.on_disk_image(&mounted.0));
        assert!(!places.on_disk_image(&elsewhere));
        assert!(!places.on_disk_image(Path::new("/Applications")));
        assert!(!places.on_disk_image(&scratch.path().join("nothing-here")));
    }

    #[test]
    fn this_machines_temporary_directory_is_temporary() {
        use crate::os::OsPlaces;
        let executable = std::env::temp_dir().join("x").join("shaman-desktop");
        assert!(
            unlasting(&executable, Platform::current(), &OsPlaces).is_some(),
            "{executable:?}"
        );
    }
}
