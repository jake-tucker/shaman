//! What a Server says of the ACP Registry and of the ACP Providers installed
//! from it (ADR-0091), for the loopback management API alone: no Peer asks
//! any of it, so none of it crosses a Pairing.
//!
//! The Registry is the public catalog of ACP Providers at
//! `cdn.agentclientprotocol.com`. A Server fetches it only when asked to
//! browse, refresh, install or update, and installs a Provider from it
//! through one of the channels its entry offers: a `binary` archive unpacked
//! into the Server's data directory, or a package `npx` or `uvx` runs.

use serde::{Deserialize, Serialize};

use crate::ProviderId;

/// How a Provider installed from the ACP Registry is launched: from a
/// `binary` archive Shaman downloads and unpacks, or from a package the
/// `npx` or `uvx` toolchain fetches and runs. Ordered by preference, so the
/// least channel an entry offers is the one installed where the user names
/// none.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpChannel {
    Binary,
    Npx,
    Uvx,
}

impl AcpChannel {
    /// Every channel, most preferred first.
    pub const ALL: [Self; 3] = [Self::Binary, Self::Npx, Self::Uvx];

    /// The channel as the ACP Registry and the API spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Npx => "npx",
            Self::Uvx => "uvx",
        }
    }
}

impl std::fmt::Display for AcpChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The ACP Registry as a Server offers it: every entry it may install, those
/// it cannot run on this machine included, and how old what it read is.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RegistryCatalog {
    pub entries: Vec<RegistryCatalogEntry>,
    /// Whether the ACP Registry could not be reached, so what is offered is what
    /// was read of it last.
    pub stale: bool,
    /// When the ACP Registry was last read, in milliseconds since the Unix epoch.
    pub fetched_at_millis: u64,
}

/// One Provider the ACP Registry offers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RegistryCatalogEntry {
    pub id: ProviderId,
    pub name: String,
    /// The version the ACP Registry offers now.
    pub version: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Every channel it may be installed through on this machine, most
    /// preferred first.
    pub available_channels: Vec<AcpChannel>,
    /// The channel installed where the user names none, where any is
    /// available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_channel: Option<AcpChannel>,
    /// Whether any channel runs on this machine: false for an entry offering
    /// only `binary` builds for other platforms.
    pub platform_supported: bool,
    /// Why the ACP Registry has quarantined it, where it has: it may still be
    /// installed, at the user's word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantine_reason: Option<String>,
    /// The version installed on this machine, where one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    /// Whether its `binary` build for this machine publishes a SHA-256 to
    /// check the download against, so a reader is told before installing
    /// that it is not checked where it publishes none. `None` where there is
    /// no `binary` build for this machine: a package a toolchain fetches is
    /// downloaded by that toolchain, not by Shaman.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum_published: Option<bool>,
}

/// A Provider installed from the ACP Registry, as this machine holds it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RegistryInstall {
    pub id: ProviderId,
    pub name: String,
    pub version: String,
    /// The channel it was installed through, which every update keeps to
    /// unless the user names another.
    pub channel: AcpChannel,
    /// Whether a `binary` install's archive was checked against the digest
    /// the ACP Registry published for it: false where it published none. `None`
    /// for a package a toolchain fetches, which Shaman downloads nothing of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum_verified: Option<bool>,
    /// The newer version the ACP Registry offered when last read, where it
    /// offered one. Never fetched to answer this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<String>,
}

/// What an install or an update from the ACP Registry asks for: a channel,
/// where the user names one over the one preferred or the one kept to. The
/// channel installed through is kept to by every update after.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RegistryInstallRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<AcpChannel>,
}

/// What an update from the ACP Registry did: the install as it stands now,
/// and whether anything changed, which nothing does where what is installed
/// is what the ACP Registry offers through the channel kept to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RegistryUpdate {
    pub install: RegistryInstall,
    pub changed: bool,
    /// How many Sessions of the Provider were Working as the new version took
    /// the old one's place: each finishes its Turn on the old version, and the
    /// next Turn runs on the new.
    #[serde(default)]
    pub draining_sessions: u32,
}

/// What a look at the ACP Registry asks: whether to read it afresh rather
/// than offer what was read of it within the last five minutes.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RegistryCatalogQuery {
    #[serde(default)]
    pub refresh: bool,
}
