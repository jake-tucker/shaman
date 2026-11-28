//! Where the `shaman` the app carries is: the only Server the app ever starts (ADR-0083).
//!
//! It is found from the app's own executable and never from `PATH`, so the app starts the `shaman` of its own
//! release and no other.

use std::path::{Path, PathBuf};

use crate::platform::Platform;

/// The `shaman` an app whose executable is `executable` carries, on `platform`.
///
/// On macOS it is `Contents/Helpers/shaman` in the app's bundle, whose executable is in `Contents/MacOS`; an
/// executable run outside a bundle, as `cargo run` runs a development build, carries the `shaman` beside it, as on
/// Windows and Linux. A function of the path and the platform alone, so every platform's answer is tested on every
/// machine.
pub(crate) fn carried_shaman(executable: &Path, platform: Platform) -> PathBuf {
    let directory = executable.parent().unwrap_or(Path::new(""));
    match platform {
        Platform::Mac => match bundle_contents(directory) {
            Some(contents) => contents.join("Helpers").join("shaman"),
            None => directory.join("shaman"),
        },
        Platform::Windows => directory.join("shaman.exe"),
        Platform::Linux => directory.join("shaman"),
    }
}

/// Whether an app whose executable is `executable` runs from a bundle on `platform`: on macOS, from a bundle's
/// `Contents/MacOS`, the rule [`carried_shaman`] finds the bundle's helper by. Windows and Linux have no bundle.
pub(crate) fn runs_from_bundle(executable: &Path, platform: Platform) -> bool {
    platform == Platform::Mac
        && bundle_contents(executable.parent().unwrap_or(Path::new(""))).is_some()
}

/// The bundle's `Contents` where `directory` is its `Contents/MacOS`.
fn bundle_contents(directory: &Path) -> Option<&Path> {
    let contents = directory
        .file_name()
        .is_some_and(|name| name == "MacOS")
        .then(|| directory.parent())??;
    contents
        .file_name()
        .is_some_and(|name| name == "Contents")
        .then_some(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory that is absolute on the platform these tests run on, whichever platform's app they place in it:
    /// `Path::is_absolute` is the running platform's.
    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\Users\someone")
        } else {
            PathBuf::from("/Users/someone")
        }
    }

    #[test]
    fn a_mac_bundle_carries_shaman_among_its_helpers() {
        let bundle = root().join("Applications").join("Shaman.app");
        let executable = bundle.join("Contents").join("MacOS").join("shaman-desktop");
        assert_eq!(
            carried_shaman(&executable, Platform::Mac),
            bundle.join("Contents").join("Helpers").join("shaman")
        );
    }

    #[test]
    fn a_mac_executable_outside_a_bundle_carries_the_shaman_beside_it() {
        let built = root().join("target").join("debug");
        assert_eq!(
            carried_shaman(&built.join("shaman-desktop"), Platform::Mac),
            built.join("shaman")
        );
        // A directory named for a bundle's executables in no bundle is not one.
        let loose = root().join("MacOS");
        assert_eq!(
            carried_shaman(&loose.join("shaman-desktop"), Platform::Mac),
            loose.join("shaman")
        );
    }

    #[test]
    fn only_a_mac_executable_in_a_bundles_contents_runs_from_it() {
        let bundle = root().join("Applications").join("Shaman.app");
        let in_bundle = bundle.join("Contents").join("MacOS").join("shaman-desktop");
        let built = root().join("target").join("debug").join("shaman-desktop");
        let loose = root().join("MacOS").join("shaman-desktop");
        assert!(runs_from_bundle(&in_bundle, Platform::Mac));
        assert!(!runs_from_bundle(&built, Platform::Mac));
        assert!(!runs_from_bundle(&loose, Platform::Mac));
        for platform in [Platform::Windows, Platform::Linux] {
            assert!(
                !runs_from_bundle(&in_bundle, platform),
                "{} has no bundle",
                platform.name()
            );
        }
    }

    #[test]
    fn windows_carries_shaman_beside_the_app() {
        let installed = root().join("AppData").join("Local").join("Shaman");
        assert_eq!(
            carried_shaman(&installed.join("shaman-desktop.exe"), Platform::Windows),
            installed.join("shaman.exe")
        );
    }

    #[test]
    fn linux_carries_shaman_beside_the_app() {
        let installed = root().join(".local").join("lib").join("shaman");
        assert_eq!(
            carried_shaman(&installed.join("shaman-desktop"), Platform::Linux),
            installed.join("shaman")
        );
    }

    #[test]
    fn nothing_is_looked_for_on_path() {
        for platform in Platform::ALL {
            let carried = carried_shaman(&root().join("shaman-desktop"), platform);
            assert!(
                carried.is_absolute(),
                "{}: {carried:?} would be looked for on PATH",
                platform.name()
            );
        }
    }
}
