//! What this machine's user has said of keeping its Server's identity key
//! in software (ADR-0096): kept in its data directory, owner-only, and never
//! in a Config Document, which may be synced to machines that have hardware
//! to keep a key in.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::runtime::{protect_current_user_file, replace_private_file};

/// The file in a data directory that holds its [`IdentityPolicy`].
const POLICY_FILE: &str = "server-identity-policy.json";

/// Software a Server's user may let a new identity key be kept in where no
/// hardware can keep it, each with risks of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SoftwareFallbackTier {
    /// The platform credential store, from which the key can be read by
    /// what the store admits, and into memory.
    System,
    /// An owner-only file in the data directory, which travels with its
    /// backups and copies.
    File,
}

impl TryFrom<crate::protocol::SoftwareFallbackTier> for SoftwareFallbackTier {
    type Error = anyhow::Error;

    fn try_from(tier: crate::protocol::SoftwareFallbackTier) -> Result<Self> {
        match tier {
            crate::protocol::SoftwareFallbackTier::System => Ok(Self::System),
            crate::protocol::SoftwareFallbackTier::File => Ok(Self::File),
            crate::protocol::SoftwareFallbackTier::Unknown => Err(anyhow::anyhow!(
                "this Shaman knows no such software to keep a key in"
            )),
        }
    }
}

impl From<SoftwareFallbackTier> for crate::protocol::SoftwareFallbackTier {
    fn from(tier: SoftwareFallbackTier) -> Self {
        match tier {
            SoftwareFallbackTier::System => Self::System,
            SoftwareFallbackTier::File => Self::File,
        }
    }
}

impl std::fmt::Display for SoftwareFallbackTier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::System => "system",
            Self::File => "file",
        })
    }
}

/// What this machine's user has said of keeping its identity key in
/// software. Every field defaults, and a field a later Shaman adds is kept
/// as it is, so either reads what the other writes.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct IdentityPolicy {
    /// The software a new key may be kept in where no hardware can keep it:
    /// none, unless its user has said so. It says nothing of a key already
    /// kept.
    pub(crate) allow_software: Option<SoftwareFallbackTier>,
    /// The fingerprint of the software-backed key whose notice that hardware
    /// could keep it instead its user dismissed.
    pub(crate) dismissed_software_notice_fingerprint: Option<String>,
    /// Whatever else a later Shaman keeps here, kept as it is.
    #[serde(flatten)]
    pub(crate) later: serde_json::Map<String, serde_json::Value>,
}

impl IdentityPolicy {
    /// Where the policy of the Server whose data directory is `data_dir` is
    /// kept.
    pub(crate) fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(POLICY_FILE)
    }

    /// The policy kept in `data_dir`: the default where none is. One there
    /// that cannot be read fails, and is never taken for the default.
    pub(crate) fn read(data_dir: &Path) -> Result<Self> {
        let path = Self::path(data_dir);
        match fs::read(&path) {
            Ok(policy) => {
                protect_current_user_file(&path)?;
                serde_json::from_slice(&policy)
                    .with_context(|| format!("read Server identity policy {path:?}"))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("read Server identity policy {path:?}"))
            }
        }
    }

    /// Changes the policy kept in `data_dir` as `change` says, keeping it
    /// again.
    pub(crate) fn change(data_dir: &Path, change: impl FnOnce(&mut Self)) -> Result<()> {
        let mut policy = Self::read(data_dir)?;
        change(&mut policy);
        policy.write(data_dir)
    }

    /// Keeps the policy in `data_dir`, owner-only, replacing what was there
    /// whole or not at all, and for good.
    pub(crate) fn write(&self, data_dir: &Path) -> Result<()> {
        let path = Self::path(data_dir);
        let mut encoded =
            serde_json::to_vec_pretty(self).context("encode Server identity policy")?;
        encoded.push(b'\n');
        replace_private_file(&path, &encoded)
            .with_context(|| format!("write Server identity policy {path:?}"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A data directory with no policy has the default one: no software
    /// allowed, nothing dismissed.
    #[test]
    fn no_policy_allows_no_software() {
        let directory = tempfile::tempdir().unwrap();
        let policy = IdentityPolicy::read(directory.path()).unwrap();
        assert_eq!(policy.allow_software, None);
        assert_eq!(policy.dismissed_software_notice_fingerprint, None);
    }

    /// A policy is kept owner-only, as written, and reads back as it was.
    #[test]
    fn a_policy_reads_back_as_it_was_written() {
        let directory = tempfile::tempdir().unwrap();
        let policy = IdentityPolicy {
            allow_software: Some(SoftwareFallbackTier::System),
            dismissed_software_notice_fingerprint: Some("sha256:abc".to_owned()),
            ..IdentityPolicy::default()
        };
        policy.write(directory.path()).unwrap();
        let path = directory.path().join("server-identity-policy.json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            json!({
                "allow_software": "system",
                "dismissed_software_notice_fingerprint": "sha256:abc",
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(IdentityPolicy::read(directory.path()).unwrap(), policy);
    }

    /// A policy missing a field takes its default, and one with a field a
    /// later Shaman added keeps it, written back as it was.
    #[test]
    fn a_policy_defaults_what_it_lacks_and_keeps_what_it_does_not_know() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server-identity-policy.json");
        fs::write(&path, r#"{ "allow_software": "file", "later": [1, 2] }"#).unwrap();

        let mut policy = IdentityPolicy::read(directory.path()).unwrap();
        assert_eq!(policy.allow_software, Some(SoftwareFallbackTier::File));
        assert_eq!(policy.dismissed_software_notice_fingerprint, None);

        policy.allow_software = None;
        policy.write(directory.path()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            json!({
                "allow_software": null,
                "dismissed_software_notice_fingerprint": null,
                "later": [1, 2],
            })
        );

        fs::write(&path, "{}").unwrap();
        assert_eq!(
            IdentityPolicy::read(directory.path()).unwrap(),
            IdentityPolicy::default()
        );
    }

    /// A policy that cannot be read fails, and is never taken for the
    /// default, which would allow less than its user said.
    #[test]
    fn an_unreadable_policy_fails() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("server-identity-policy.json"),
            r#"{ "allow_software": "floppy" }"#,
        )
        .unwrap();
        let error = IdentityPolicy::read(directory.path()).unwrap_err();
        assert!(
            format!("{error:#}").starts_with("read Server identity policy"),
            "{error:#}"
        );
    }
}
