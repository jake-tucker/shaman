//! What this machine has installed from the ACP Registry, kept in `acp-providers.json` under
//! the data directory: for each Provider, the version installed, the channel it was installed
//! through, and how it is launched. Machine-local, so it never lives in a Config Document
//! (ADR-0091). The file is replaced whole on every change, so a crash leaves the old record or
//! the new one, never part of either.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    protocol::{AcpChannel, ProviderId, ProviderSource, RegistryInstall},
    provider::AcpProvider,
};

use super::unpack::relative_command;

/// The file under the data directory the installs are recorded in.
pub(crate) const INSTALLS_FILE: &str = "acp-providers.json";
/// The directory under the data directory each `binary` install is unpacked beneath, as
/// `<id>/<version>/`.
pub(crate) const INSTALLS_DIRECTORY: &str = "acp-providers";

/// The names Windows reserves for devices, which no directory may take, whatever follows a
/// dot.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// What `acp-providers.json` holds.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Installs {
    #[serde(default)]
    pub(crate) providers: BTreeMap<String, InstallRecord>,
}

/// One Provider installed from the ACP Registry.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct InstallRecord {
    pub(crate) name: String,
    pub(crate) version: String,
    /// What was installed, through the channel it was installed through, which every update
    /// keeps to unless the user names another.
    pub(crate) installed: Installed,
    /// The arguments the ACP Registry entry runs it with.
    #[serde(default)]
    pub(crate) args: Vec<String>,
    /// What of the entry's `env` survived the denylist.
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
}

/// What an install put on this machine, by the channel it was installed through.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "channel", rename_all = "lowercase")]
pub(crate) enum Installed {
    /// An archive unpacked into its version's directory.
    Binary {
        /// The executable, relative to that directory, spelled with `/`.
        executable: String,
        /// Whether the archive matched the SHA-256 the ACP Registry published for it, rather
        /// than its publishing none.
        checksum_verified: bool,
    },
    /// A package `npx` runs, its version pinned.
    Npx { package: String },
    /// A package `uvx` runs, its version pinned.
    Uvx { package: String },
}

impl Installed {
    pub(crate) fn channel(&self) -> AcpChannel {
        match self {
            Self::Binary { .. } => AcpChannel::Binary,
            Self::Npx { .. } => AcpChannel::Npx,
            Self::Uvx { .. } => AcpChannel::Uvx,
        }
    }
}

/// Why `acp-providers.json` could not be read.
#[derive(Clone, Debug)]
pub(crate) struct InstallsUnreadable(pub(crate) String);

impl Installs {
    /// What `acp-providers.json` under `data_dir` holds: nothing where there is no such file,
    /// and why not where it cannot be read, which is never taken for nothing installed.
    pub(crate) fn load(data_dir: &Path) -> Result<Self, InstallsUnreadable> {
        let path = data_dir.join(INSTALLS_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(InstallsUnreadable(error.to_string())),
        };
        serde_json::from_slice(&bytes).map_err(|error| InstallsUnreadable(error.to_string()))
    }

    /// Replaces `acp-providers.json` under `data_dir` with this, whole.
    pub(crate) fn save(&self, data_dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let bytes = serde_json::to_vec_pretty(self)?;
        crate::runtime::replace_private_file(&data_dir.join(INSTALLS_FILE), &bytes)
    }
}

/// The directory every version of `id` is unpacked beneath.
pub(crate) fn provider_directory(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join(INSTALLS_DIRECTORY).join(id)
}

/// The directory `version` of `id` is unpacked into.
pub(crate) fn version_directory(data_dir: &Path, id: &str, version: &str) -> PathBuf {
    provider_directory(data_dir, id).join(version)
}

/// Whether `version` may name a directory of its own on every platform: one path component
/// of letters, digits, `.`, `_`, `+` and `-`, ending in neither a dot nor a space, and no name
/// Windows reserves for a device.
pub(crate) fn safe_version(version: &str) -> bool {
    let stem = version.split('.').next().unwrap_or_default();
    !version.is_empty()
        && version.len() <= 64
        && !version.ends_with(['.', ' '])
        && version
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._+-".contains(character))
        && !WINDOWS_RESERVED_NAMES
            .iter()
            .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

impl InstallRecord {
    /// The Provider this install launches as, offered from the ACP Registry under `id`, or
    /// `None` where the record could launch nothing safely.
    pub(crate) fn provider(&self, id: &ProviderId, data_dir: &Path) -> Option<AcpProvider> {
        let (command, leading) = match &self.installed {
            Installed::Binary { executable, .. } => {
                if !safe_version(&self.version) {
                    return None;
                }
                let relative = relative_command(executable)?;
                let command = version_directory(data_dir, id.as_str(), &self.version)
                    .join(relative)
                    .into_os_string();
                (command, Vec::new())
            }
            // `--` ends npx's own options, so nothing after it is read as one.
            Installed::Npx { package } => (
                "npx".into(),
                vec!["--yes".to_owned(), "--".to_owned(), package.clone()],
            ),
            Installed::Uvx { package } => ("uvx".into(), vec![package.clone()]),
        };
        let install_fix = match &self.installed {
            Installed::Binary { .. } => format!(
                "reinstall {} from the ACP registry in Shaman's settings",
                self.name
            ),
            Installed::Npx { .. } | Installed::Uvx { .. } => {
                crate::provider::acp::toolchain_install_fix(&self.name, &command).unwrap_or_else(
                    || {
                        format!(
                            "install {}, which Shaman launches it through",
                            command.display()
                        )
                    },
                )
            }
        };
        Some(
            AcpProvider::new(id.clone(), ProviderSource::Registry, &self.name, command)
                .with_args(leading.into_iter().chain(self.args.iter().cloned()))
                .with_env(self.env.clone())
                .with_install_fix(install_fix),
        )
    }

    /// The install as the loopback API reads it, beside the version the ACP Registry offered
    /// when last read.
    pub(crate) fn view(&self, id: &str, offered: Option<String>) -> RegistryInstall {
        RegistryInstall {
            id: ProviderId::new(id.to_owned()),
            name: self.name.clone(),
            version: self.version.clone(),
            channel: self.installed.channel(),
            checksum_verified: match &self.installed {
                Installed::Binary {
                    checksum_verified, ..
                } => Some(*checksum_verified),
                Installed::Npx { .. } | Installed::Uvx { .. } => None,
            },
            update_available: offered.filter(|offered| *offered != self.version),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::safe_version;

    #[test]
    fn a_version_names_one_safe_directory_on_every_platform() {
        for safe in ["2.4.3", "1.0.0-preview.4", "1.0.0+build_7", "console"] {
            assert!(safe_version(safe), "{safe}");
        }
        for unsafe_version in [
            "", ".", "..", "1/2", "..\\x", "1 0", "a:b", "1.0.", "1.0 ", "CON", "nul.1", "Com1",
            "lpt9.0.0",
        ] {
            assert!(!safe_version(unsafe_version), "{unsafe_version}");
        }
    }
}
