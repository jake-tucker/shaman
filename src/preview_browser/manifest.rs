//! Pinned Chrome Headless Shell release manifest and host-platform resolution.
//!
//! Each Shaman release pins exact Chrome for Testing `chrome-headless-shell`
//! versions, download URLs, archive byte lengths, SHA-256 digests, and
//! relative executable paths per supported platform. Updates happen
//! deliberately with Shaman releases rather than floating against upstream.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

/// The Chrome for Testing `chrome-headless-shell` version pinned by this Shaman release.
pub const PINNED_VERSION: &str = "159.0.8154.107";

/// Supported Chrome for Testing platform identifiers for `chrome-headless-shell`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserPlatform {
    Linux64,
    LinuxArm64,
    MacArm64,
    MacX64,
    Win64,
}

impl BrowserPlatform {
    /// All platforms covered by Shaman's pinned manifest.
    pub const ALL: [Self; 5] = [
        Self::Linux64,
        Self::LinuxArm64,
        Self::MacArm64,
        Self::MacX64,
        Self::Win64,
    ];

    /// Chrome for Testing platform identifier used in directory and archive names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux64 => "linux64",
            Self::LinuxArm64 => "linux-arm64",
            Self::MacArm64 => "mac-arm64",
            Self::MacX64 => "mac-x64",
            Self::Win64 => "win64",
        }
    }

    /// Relative path to the `chrome-headless-shell` binary inside the official zip archive.
    pub const fn default_executable_relative_path(self) -> &'static str {
        match self {
            Self::Linux64 => "chrome-headless-shell-linux64/chrome-headless-shell",
            Self::LinuxArm64 => "chrome-headless-shell-linux-arm64/chrome-headless-shell",
            Self::MacArm64 => "chrome-headless-shell-mac-arm64/chrome-headless-shell",
            Self::MacX64 => "chrome-headless-shell-mac-x64/chrome-headless-shell",
            Self::Win64 => "chrome-headless-shell-win64/chrome-headless-shell.exe",
        }
    }
}

impl fmt::Display for BrowserPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classified host operating system family for platform-specific diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
    Other,
}

/// Host operating system and CPU architecture used to select a pinned archive.
///
/// Injectable so tests can exercise unsupported hosts and cross-platform
/// selection on any machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSpec {
    pub os: String,
    pub arch: String,
}

impl HostSpec {
    /// The host this binary was compiled for.
    pub fn current() -> Self {
        Self::new(std::env::consts::OS, std::env::consts::ARCH)
    }

    pub fn new(os: impl Into<String>, arch: impl Into<String>) -> Self {
        Self {
            os: os.into(),
            arch: arch.into(),
        }
    }

    /// Classifies `self.os` into a typed [`HostOs`] family.
    pub fn os_kind(&self) -> HostOs {
        match self.os.as_str() {
            "linux" => HostOs::Linux,
            "macos" => HostOs::MacOs,
            "windows" => HostOs::Windows,
            _ => HostOs::Other,
        }
    }

    /// Resolves this host to the pinned [`BrowserPlatform`], or returns an
    /// actionable [`UnsupportedHost`] error when no pinned build exists.
    pub fn resolve_platform(&self) -> Result<BrowserPlatform, UnsupportedHost> {
        match (self.os_kind(), self.arch.as_str()) {
            (HostOs::Linux, "x86_64") => Ok(BrowserPlatform::Linux64),
            (HostOs::Linux, "aarch64") => Ok(BrowserPlatform::LinuxArm64),
            (HostOs::MacOs, "aarch64") => Ok(BrowserPlatform::MacArm64),
            (HostOs::MacOs, "x86_64") => Ok(BrowserPlatform::MacX64),
            // Windows 11 ARM64 executes x64 binaries via built-in emulation; Chrome for Testing
            // publishes `win64` rather than a native `win-arm64` headless shell archive.
            (HostOs::Windows, "x86_64" | "aarch64") => Ok(BrowserPlatform::Win64),
            _ => Err(UnsupportedHost {
                os: self.os.clone(),
                arch: self.arch.clone(),
            }),
        }
    }
}

/// Returned when the host OS/architecture has no pinned Chrome Headless Shell archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnsupportedHost {
    pub os: String,
    pub arch: String,
}

impl fmt::Display for UnsupportedHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "managed preview browser is not supported on {}/{} (supported hosts: Linux x86_64/aarch64, macOS aarch64/x86_64, Windows x86_64/aarch64)",
            self.os, self.arch
        )
    }
}

impl std::error::Error for UnsupportedHost {}

/// A single pinned Chrome Headless Shell archive for one platform.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedArchive {
    pub version: String,
    pub platform: BrowserPlatform,
    pub url: String,
    pub length: u64,
    pub sha256: String,
    pub executable_relative_path: String,
}

impl PinnedArchive {
    /// Validates manifest invariants for this entry.
    pub fn validate(&self) -> Result<(), String> {
        if !is_safe_version(&self.version) {
            return Err(format!("invalid pinned version `{}`", self.version));
        }
        if self.url.is_empty() {
            return Err(format!("empty download URL for {}", self.platform));
        }
        let parsed = reqwest::Url::parse(&self.url)
            .map_err(|error| format!("invalid download URL for {}: {error}", self.platform))?;
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(format!(
                "unsupported download URL scheme `{}` for {}",
                parsed.scheme(),
                self.platform
            ));
        }
        if self.length == 0 {
            return Err(format!(
                "pinned length for {} must be non-zero",
                self.platform
            ));
        }
        if !is_valid_sha256_hex(&self.sha256) {
            return Err(format!(
                "invalid SHA-256 digest `{}` for {}",
                self.sha256, self.platform
            ));
        }
        if !is_safe_relative_executable(&self.executable_relative_path) {
            return Err(format!(
                "unsafe executable path `{}` for {}",
                self.executable_relative_path, self.platform
            ));
        }
        Ok(())
    }
}

/// Complete manifest of pinned Chrome Headless Shell archives shipped with Shaman.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserManifest {
    pub version: String,
    pub archives: BTreeMap<BrowserPlatform, PinnedArchive>,
}

impl BrowserManifest {
    /// The pinned manifest compiled into this Shaman release.
    pub fn pinned() -> Self {
        let mut archives = BTreeMap::new();
        let entries = [
            (
                BrowserPlatform::Linux64,
                "https://storage.googleapis.com/chrome-for-testing-public/159.0.8154.107/linux64/chrome-headless-shell-linux64.zip",
                131_925_368u64,
                "1d9dc38e80e56bf5e2924cb884b0a28323657c10def0a600649c95b48a245fad",
            ),
            (
                BrowserPlatform::LinuxArm64,
                "https://storage.googleapis.com/chrome-for-testing-public/159.0.8154.107/linux-arm64/chrome-headless-shell-linux-arm64.zip",
                130_052_307u64,
                "d7ed30fd4414c0d0dbd05f2b250f741a3cf78905e1785ad7bfac1b1b59c689a7",
            ),
            (
                BrowserPlatform::MacArm64,
                "https://storage.googleapis.com/chrome-for-testing-public/159.0.8154.107/mac-arm64/chrome-headless-shell-mac-arm64.zip",
                105_902_845u64,
                "9a9c2cff56c9ffc05461394b616f8783e4fa78fafc8b25a719f73230589dcc89",
            ),
            (
                BrowserPlatform::MacX64,
                "https://storage.googleapis.com/chrome-for-testing-public/159.0.8154.107/mac-x64/chrome-headless-shell-mac-x64.zip",
                111_951_406u64,
                "f5e2e42b5e6fcf59c18423fbfee617595a105833b563230ba89490f9029c72f4",
            ),
            (
                BrowserPlatform::Win64,
                "https://storage.googleapis.com/chrome-for-testing-public/159.0.8154.107/win64/chrome-headless-shell-win64.zip",
                130_119_108u64,
                "e0bdeaf6b4a999e5b88e5ca095a3a9f1d936d67def0af2175559b8b3144b0604",
            ),
        ];

        for (platform, url, length, sha256) in entries {
            archives.insert(
                platform,
                PinnedArchive {
                    version: PINNED_VERSION.to_owned(),
                    platform,
                    url: url.to_owned(),
                    length,
                    sha256: sha256.to_owned(),
                    executable_relative_path: platform
                        .default_executable_relative_path()
                        .to_owned(),
                },
            );
        }

        Self {
            version: PINNED_VERSION.to_owned(),
            archives,
        }
    }

    /// Builds a single-platform manifest, primarily for tests using controlled archives.
    pub fn single(archive: PinnedArchive) -> Self {
        let version = archive.version.clone();
        let mut archives = BTreeMap::new();
        archives.insert(archive.platform, archive);
        Self { version, archives }
    }

    /// Resolves the pinned archive for `host`.
    pub fn for_host(&self, host: &HostSpec) -> Result<&PinnedArchive, UnsupportedHost> {
        let platform = host.resolve_platform()?;
        self.archives.get(&platform).ok_or_else(|| UnsupportedHost {
            os: host.os.clone(),
            arch: host.arch.clone(),
        })
    }

    /// Verifies that every entry in the manifest is well-formed and matches the manifest version.
    pub fn validate(&self) -> Result<(), String> {
        if !is_safe_version(&self.version) {
            return Err(format!("invalid manifest version `{}`", self.version));
        }
        if self.archives.is_empty() {
            return Err("manifest has no platform archives".to_owned());
        }
        for (platform, archive) in &self.archives {
            if archive.platform != *platform {
                return Err(format!(
                    "manifest key {} does not match archive platform {}",
                    platform, archive.platform
                ));
            }
            if archive.version != self.version {
                return Err(format!(
                    "archive version `{}` for {} does not match manifest version `{}`",
                    archive.version, platform, self.version
                ));
            }
            archive.validate()?;
        }
        Ok(())
    }
}

/// Whether `version` is safe as a single directory name on all supported platforms.
pub(crate) fn is_safe_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version != "."
        && version != ".."
        && !version.ends_with(['.', ' '])
        && version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '+'))
}

/// Whether `digest` is a 64-character lowercase hexadecimal SHA-256 string.
pub(crate) fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `relative` is a safe slash-separated relative path inside an archive.
pub(crate) fn is_safe_relative_executable(relative: &str) -> bool {
    if relative.is_empty()
        || relative.starts_with(['/', '\\'])
        || relative.contains(['\\', ':', '\0'])
    {
        return false;
    }
    let mut parts = 0usize;
    for segment in relative.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return false;
        }
        parts += 1;
    }
    parts > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_manifest_covers_every_supported_platform_with_valid_https_pins() {
        let manifest = BrowserManifest::pinned();
        manifest
            .validate()
            .expect("pinned manifest invariants must hold");

        for platform in BrowserPlatform::ALL {
            let archive = manifest
                .archives
                .get(&platform)
                .unwrap_or_else(|| panic!("missing pinned archive for {platform}"));
            assert!(
                archive.url.starts_with("https://"),
                "pinned archive for {platform} must use HTTPS: {}",
                archive.url
            );
            assert!(archive.length > 1_000_000, "{platform} length too small");
            assert_eq!(archive.sha256.len(), 64);
        }
    }

    #[test]
    fn host_resolution_maps_supported_hosts_and_rejects_unsupported_ones() {
        let supported = [
            ("linux", "x86_64", BrowserPlatform::Linux64),
            ("linux", "aarch64", BrowserPlatform::LinuxArm64),
            ("macos", "aarch64", BrowserPlatform::MacArm64),
            ("macos", "x86_64", BrowserPlatform::MacX64),
            ("windows", "x86_64", BrowserPlatform::Win64),
            ("windows", "aarch64", BrowserPlatform::Win64),
        ];
        for (os, arch, expected) in supported {
            let resolved = HostSpec::new(os, arch)
                .resolve_platform()
                .unwrap_or_else(|error| panic!("{os}/{arch} should resolve: {error}"));
            assert_eq!(resolved, expected);
        }

        for (os, arch) in [
            ("freebsd", "x86_64"),
            ("linux", "riscv64"),
            ("linux", "x86"),
            ("windows", "x86"),
        ] {
            let error = HostSpec::new(os, arch)
                .resolve_platform()
                .expect_err("unsupported host must fail");
            assert_eq!(error.os, os);
            assert_eq!(error.arch, arch);
            assert!(error.to_string().contains(os));
            assert!(error.to_string().contains(arch));
        }
    }
}
