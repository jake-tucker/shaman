//! The five targets every release is built for, and the archives a release carries for each.

use crate::ArchiveKind;

/// A target a release is built for: its triple, and the kind of archive its bare `shaman` and its desktop app are
/// each packaged as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub triple: &'static str,
    pub bare: ArchiveKind,
    /// The archive an updater installs the desktop app from. On macOS it is the `.zip` of the stapled `Shaman.app`
    /// made beside the `.dmg`, which a manifest never names.
    pub desktop: ArchiveKind,
}

/// Every target a release is built for, as `build.yml` and `desktop.yml` build them.
pub const TARGETS: [Target; 5] = [
    Target {
        triple: "x86_64-unknown-linux-gnu",
        bare: ArchiveKind::TarGz,
        desktop: ArchiveKind::TarGz,
    },
    Target {
        triple: "aarch64-unknown-linux-gnu",
        bare: ArchiveKind::TarGz,
        desktop: ArchiveKind::TarGz,
    },
    Target {
        triple: "aarch64-apple-darwin",
        bare: ArchiveKind::TarGz,
        desktop: ArchiveKind::Zip,
    },
    Target {
        triple: "x86_64-pc-windows-msvc",
        bare: ArchiveKind::Zip,
        desktop: ArchiveKind::Zip,
    },
    Target {
        triple: "aarch64-pc-windows-msvc",
        bare: ArchiveKind::Zip,
        desktop: ArchiveKind::Zip,
    },
];

impl Target {
    /// The bare `shaman` archive's name on the release `tag`, as `build.yml` names it.
    pub fn bare_filename(&self, tag: &str) -> String {
        format!("shaman-{tag}-{}{}", self.triple, self.bare.extension())
    }

    /// The desktop app's updater archive's name on the release `tag`, as `scripts/package-desktop.sh` names it.
    pub fn desktop_filename(&self, tag: &str) -> String {
        format!(
            "shaman-desktop-{tag}-{}{}",
            self.triple,
            self.desktop.extension()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_each_archive_as_the_workflows_do() {
        let mac = TARGETS
            .iter()
            .find(|target| target.triple == "aarch64-apple-darwin")
            .unwrap();
        assert_eq!(
            mac.bare_filename("v0.5.3"),
            "shaman-v0.5.3-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            mac.desktop_filename("v0.5.3"),
            "shaman-desktop-v0.5.3-aarch64-apple-darwin.zip"
        );
        let windows = TARGETS
            .iter()
            .find(|target| target.triple == "x86_64-pc-windows-msvc")
            .unwrap();
        assert_eq!(
            windows.bare_filename("v0.5.3"),
            "shaman-v0.5.3-x86_64-pc-windows-msvc.zip"
        );
        let linux = TARGETS
            .iter()
            .find(|target| target.triple == "x86_64-unknown-linux-gnu")
            .unwrap();
        assert_eq!(
            linux.desktop_filename("v0.5.3"),
            "shaman-desktop-v0.5.3-x86_64-unknown-linux-gnu.tar.gz"
        );
    }

    #[test]
    fn the_targets_are_the_ones_the_workflows_build() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for workflow in ["build.yml", "desktop.yml"] {
            let text =
                std::fs::read_to_string(root.join(".github/workflows").join(workflow)).unwrap();
            for target in TARGETS {
                assert!(
                    text.contains(&format!("target: {}", target.triple)),
                    "{workflow} does not build {}",
                    target.triple
                );
            }
        }
    }
}
