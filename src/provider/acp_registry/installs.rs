//! What this machine has installed from the ACP Registry, kept in `acp-providers.json` under
//! the data directory: for each Provider, the version and channel installed and how it is
//! launched. Machine-local, so it never lives in a Config Document (ADR-0091). The file is
//! replaced whole on every change, so a crash leaves the old record or the new one, never
//! part of either.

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

/// What `acp-providers.json` holds.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Installs {
    #[serde(default)]
    pub(crate) providers: BTreeMap<String, InstallRecord>,
}

/// One Provider installed from the Registry.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct InstallRecord {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) channel: AcpChannel,
    /// Whether the user chose the channel, so an update keeps to it.
    #[serde(default)]
    pub(crate) channel_pinned: bool,
    /// For `binary`, the executable relative to its version's directory, spelled with `/`;
    /// for `npx` or `uvx`, the toolchain's own name.
    pub(crate) command: String,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    /// What of the entry's `env` survived the denylist.
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checksum_verified: Option<bool>,
}

impl Installs {
    /// What `acp-providers.json` under `data_dir` holds: nothing where there is none, or where
    /// it cannot be read, which reaches the Log.
    pub(crate) fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(INSTALLS_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                tracing::error!(
                    ?path,
                    "could not read what is installed from the ACP Registry: {error}"
                );
                return Self::default();
            }
        };
        serde_json::from_slice(&bytes)
            .inspect_err(|error| {
                tracing::error!(
                    ?path,
                    "what is installed from the ACP Registry is unreadable: {error}"
                );
            })
            .unwrap_or_default()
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

/// Whether `version` may name a directory of its own: one path component of letters, digits,
/// `.`, `_`, `+` and `-`, and neither `.` nor `..`.
pub(crate) fn safe_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version != "."
        && version != ".."
        && version
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._+-".contains(character))
}

impl InstallRecord {
    /// The Provider this install launches as, offered from the Registry under `id`, or `None`
    /// where the record could launch nothing safely.
    pub(crate) fn provider(&self, id: &ProviderId, data_dir: &Path) -> Option<AcpProvider> {
        let command = match self.channel {
            AcpChannel::Binary => {
                if !safe_version(&self.version) {
                    return None;
                }
                let relative = relative_command(&self.command)?;
                version_directory(data_dir, id.as_str(), &self.version)
                    .join(relative)
                    .into_os_string()
            }
            AcpChannel::Npx | AcpChannel::Uvx => self.command.clone().into(),
        };
        let install_fix = match self.channel {
            AcpChannel::Binary => format!(
                "reinstall {} from the ACP registry in Shaman's settings",
                self.name
            ),
            AcpChannel::Npx | AcpChannel::Uvx => {
                crate::provider::acp::toolchain_install_fix(&self.name, &command).unwrap_or_else(
                    || format!("install {}, which Shaman launches it through", self.command),
                )
            }
        };
        Some(
            AcpProvider::new(id.clone(), ProviderSource::Registry, &self.name, command)
                .with_args(self.args.iter().cloned())
                .with_env(self.env.clone())
                .with_install_fix(install_fix),
        )
    }

    /// The install as the loopback API reads it, beside the newer version the Registry
    /// offered when last read.
    pub(crate) fn view(&self, id: &str, update_available: Option<String>) -> RegistryInstall {
        RegistryInstall {
            id: ProviderId::new(id.to_owned()),
            name: self.name.clone(),
            version: self.version.clone(),
            channel: self.channel,
            channel_pinned: self.channel_pinned,
            checksum_verified: self.checksum_verified,
            update_available: update_available.filter(|offered| *offered != self.version),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::safe_version;

    #[test]
    fn a_version_names_one_safe_directory() {
        for safe in ["2.4.3", "1.0.0-preview.4", "1.0.0+build_7"] {
            assert!(safe_version(safe), "{safe}");
        }
        for unsafe_version in ["", ".", "..", "1/2", "..\\x", "1 0", "a:b"] {
            assert!(!safe_version(unsafe_version), "{unsafe_version}");
        }
    }
}
