//! Channel-local Windows WSL2 distro record store (Spec #1034 Sections 6.1,
//! 6.4, 7.4; ADR-0103; ADR-0104).
//!
//! Persists one record per configured `(distro, channel)` in
//! `data_dir/wsl-distros.json` beside `wsl-serving.json`, `peers.json`, and
//! `remotes.json` — naturally isolated per `SHAMAN_CHANNEL` because `data_dir`
//! is already channel-scoped.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::pairing::write_private_json;

/// Channel-local file under `data_dir` persisting configured WSL2 distro records.
pub const WSL_DISTROS_FILE: &str = "wsl-distros.json";

/// Persisted Windows-side record for one configured WSL2 distribution in the
/// active `SHAMAN_CHANNEL`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslDistroRecord {
    /// WSL2 distribution name (e.g. `"Ubuntu-24.04"`).
    pub distro: String,
    /// Paired Remote name on this Windows Server (e.g. `"Ubuntu-24.04"`).
    pub remote_name: String,
    /// Stable 32-bit vsock port allocated for `(distro, channel)` in
    /// `0x5348_0000..=0x5348_FFFF`.
    pub vsock_port: u32,
    /// Resolved absolute Linux executable path inside the distro (e.g.
    /// `"/home/user/.local/bin/shaman"`), invoked directly by `__wsl-keep`
    /// and updates without relying on non-login `PATH`.
    pub linux_executable: String,
}

/// Thread-safe channel-local store for [`WslDistroRecord`] entries.
#[derive(Clone)]
pub struct WslDistroStore {
    file: PathBuf,
    records: Arc<RwLock<Vec<WslDistroRecord>>>,
}

impl WslDistroStore {
    /// Loads existing WSL distro records from `data_dir/wsl-distros.json`,
    /// starting empty when the file does not exist yet.
    pub fn load(data_dir: &Path) -> Result<Self> {
        let file = data_dir.join(WSL_DISTROS_FILE);
        let records = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("decode WSL distro records {}", file.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("read WSL distro records {}", file.display()));
            }
        };
        Ok(Self {
            file,
            records: Arc::new(RwLock::new(records)),
        })
    }

    /// Returns all persisted WSL distro records in stored order.
    pub fn list(&self) -> Vec<WslDistroRecord> {
        self.records
            .read()
            .expect("WSL distro record lock is not poisoned")
            .clone()
    }

    /// Looks up the record for WSL distribution `distro`.
    pub fn by_distro(&self, distro: &str) -> Option<WslDistroRecord> {
        self.records
            .read()
            .expect("WSL distro record lock is not poisoned")
            .iter()
            .find(|record| record.distro == distro)
            .cloned()
    }

    /// Looks up the record associated with paired Remote `remote_name`.
    pub fn by_remote(&self, remote_name: &str) -> Option<WslDistroRecord> {
        self.records
            .read()
            .expect("WSL distro record lock is not poisoned")
            .iter()
            .find(|record| record.remote_name == remote_name)
            .cloned()
    }

    /// Inserts or replaces the record for `record.distro` (also replacing any
    /// stale entry claiming the same `remote_name`) and atomically persists to
    /// `data_dir/wsl-distros.json`.
    pub fn upsert(&self, record: WslDistroRecord) -> Result<()> {
        let mut records = self
            .records
            .write()
            .expect("WSL distro record lock is not poisoned");
        let mut next = records.clone();
        if let Some(existing) = next.iter_mut().find(|item| item.distro == record.distro) {
            *existing = record;
        } else {
            next.retain(|item| item.remote_name != record.remote_name);
            next.push(record);
        }
        write_private_json(&self.file, &next)?;
        *records = next;
        Ok(())
    }

    /// Removes the record for `distro` and persists the change.
    pub fn remove_by_distro(&self, distro: &str) -> Result<Option<WslDistroRecord>> {
        let mut records = self
            .records
            .write()
            .expect("WSL distro record lock is not poisoned");
        let Some(pos) = records.iter().position(|item| item.distro == distro) else {
            return Ok(None);
        };
        let mut next = records.clone();
        let removed = next.remove(pos);
        write_private_json(&self.file, &next)?;
        *records = next;
        Ok(Some(removed))
    }

    /// Removes the record for paired Remote `remote_name` and persists the change.
    pub fn remove_by_remote(&self, remote_name: &str) -> Result<Option<WslDistroRecord>> {
        let mut records = self
            .records
            .write()
            .expect("WSL distro record lock is not poisoned");
        let Some(pos) = records
            .iter()
            .position(|item| item.remote_name == remote_name)
        else {
            return Ok(None);
        };
        let mut next = records.clone();
        let removed = next.remove(pos);
        write_private_json(&self.file, &next)?;
        *records = next;
        Ok(Some(removed))
    }

    /// Updates `remote_name` from `old_name` to `new_name` when a paired WSL
    /// Remote is renamed on Windows. Returns whether a record was updated.
    pub fn rename_remote(&self, old_name: &str, new_name: &str) -> Result<bool> {
        let mut records = self
            .records
            .write()
            .expect("WSL distro record lock is not poisoned");
        let Some(pos) = records.iter().position(|item| item.remote_name == old_name) else {
            return Ok(false);
        };
        let mut next = records.clone();
        next[pos].remote_name = new_name.to_owned();
        write_private_json(&self.file, &next)?;
        *records = next;
        Ok(true)
    }

    /// Clears every persisted WSL distro record (e.g. when resetting Windows's
    /// identity key forgets every Remote) and returns the removed records.
    pub fn clear(&self) -> Result<Vec<WslDistroRecord>> {
        let mut records = self
            .records
            .write()
            .expect("WSL distro record lock is not poisoned");
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let empty: Vec<WslDistroRecord> = Vec::new();
        write_private_json(&self.file, &empty)?;
        Ok(std::mem::take(&mut *records))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distro_store_persists_per_channel_and_supports_upsert_rename_remove() {
        let root = tempfile::tempdir().unwrap();
        let release_dir = root.path().join("release");
        let dev_dir = root.path().join("dev");
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::create_dir_all(&dev_dir).unwrap();

        let release = WslDistroStore::load(&release_dir).unwrap();
        let dev = WslDistroStore::load(&dev_dir).unwrap();
        assert!(release.list().is_empty());

        let ubuntu_release = WslDistroRecord {
            distro: "Ubuntu-24.04".to_owned(),
            remote_name: "Ubuntu-24.04".to_owned(),
            vsock_port: 0x5348_0001,
            linux_executable: "/home/user/.local/bin/shaman".to_owned(),
        };
        let ubuntu_dev = WslDistroRecord {
            distro: "Ubuntu-24.04".to_owned(),
            remote_name: "Ubuntu-24.04".to_owned(),
            vsock_port: 0x5348_0002,
            linux_executable: "/home/user/src/shaman/target/debug/shaman".to_owned(),
        };

        release.upsert(ubuntu_release.clone()).unwrap();
        dev.upsert(ubuntu_dev.clone()).unwrap();

        // Reloading from disk preserves channel isolation.
        let reloaded_release = WslDistroStore::load(&release_dir).unwrap();
        let reloaded_dev = WslDistroStore::load(&dev_dir).unwrap();
        assert_eq!(
            reloaded_release.by_distro("Ubuntu-24.04"),
            Some(ubuntu_release)
        );
        assert_eq!(reloaded_dev.by_distro("Ubuntu-24.04"), Some(ubuntu_dev));

        // Renaming a Remote updates only that channel's record.
        assert!(
            reloaded_release
                .rename_remote("Ubuntu-24.04", "ubuntu")
                .unwrap()
        );
        assert!(reloaded_release.by_remote("Ubuntu-24.04").is_none());
        assert_eq!(
            reloaded_release.by_remote("ubuntu").unwrap().distro,
            "Ubuntu-24.04"
        );
        assert_eq!(
            reloaded_dev.by_remote("Ubuntu-24.04").unwrap().vsock_port,
            0x5348_0002
        );

        // Removing by Remote name clears the record cleanly.
        let removed = reloaded_release.remove_by_remote("ubuntu").unwrap();
        assert_eq!(removed.unwrap().distro, "Ubuntu-24.04");
        assert!(
            WslDistroStore::load(&release_dir)
                .unwrap()
                .list()
                .is_empty()
        );
        assert_eq!(WslDistroStore::load(&dev_dir).unwrap().list().len(), 1);
    }
}
