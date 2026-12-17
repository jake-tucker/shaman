//! Channel-local host-only WSL serving state and deterministic vsock port
//! allocation (ADR-0103).
//!
//! WSL serving enablement and the assigned 32-bit vsock port live in
//! `data_dir/wsl-serving.json` beside `peers.json` and `remotes.json` with
//! zero new `SCHEMA` Settings. The listener is still governed by
//! `serving.enabled`: turning Serving off stops it along with every other way,
//! while enabling WSL serving leaves `serving.listener` (LAN) and
//! `serving.relays` untouched.

use std::{collections::HashSet, io, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    pairing::{Redeemer, VmId, write_private_json},
    protocol::Way,
};

/// Channel-local file under `data_dir` persisting WSL serving state.
pub(crate) const WSL_SERVING_FILE: &str = "wsl-serving.json";

/// Start of the dedicated 32-bit vsock port range for WSL2 `(distro, channel)` listeners.
pub const WSL_DISTRO_PORT_START: u32 = 0x5348_0000;
/// Inclusive end of the WSL2 `(distro, channel)` vsock port range.
pub const WSL_DISTRO_PORT_END: u32 = 0x5348_FFFF;
/// Number of ports in the WSL2 `(distro, channel)` range.
pub const WSL_DISTRO_PORT_COUNT: u32 = 0x1_0000;

/// Start of the dedicated 32-bit vsock port range for Windows `channel` host listeners.
pub const WINDOWS_HOST_PORT_START: u32 = 0x5349_0000;
/// Inclusive end of the Windows `channel` host vsock port range.
pub const WINDOWS_HOST_PORT_END: u32 = 0x5349_FFFF;
/// Number of ports in the Windows `channel` host range.
pub const WINDOWS_HOST_PORT_COUNT: u32 = 0x1_0000;

/// Channel-local WSL serving state persisted in `data_dir/wsl-serving.json`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslServingState {
    /// Whether the host-only WSL listener runs whenever `serving.enabled` is true.
    #[serde(default)]
    pub enabled: bool,
    /// The stable 32-bit vsock port assigned to this Server's channel (and
    /// distro inside WSL2), persisted so `remotes.json` stays stable across
    /// restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
}

/// Live state of this Server's host-only WSL listener.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum WslListenerState {
    /// WSL serving is disabled, or Serving itself is off.
    #[default]
    Off,
    /// WSL serving is enabled on Windows for `port`, waiting for a live `VmId`
    /// to bind against (never uses `HV_GUID_WILDCARD`).
    WaitingForVmId { port: u32 },
    /// Actively accepting incoming Hyper-V / vsock connections.
    Open { port: u32, vm_id: Option<VmId> },
    /// Binding the WSL listener on `port` failed.
    Failed { port: u32, reason: String },
}

impl WslListenerState {
    /// The `Way::Wsl` this Server can offer right now, if the listener is open.
    pub(crate) fn open_way(&self) -> Option<Way> {
        match *self {
            Self::Open { port, .. } => Some(Way::Wsl { port }),
            Self::Off | Self::WaitingForVmId { .. } | Self::Failed { .. } => None,
        }
    }
}

/// Which side and identity key a deterministic vsock port is allocated for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WslPortScope<'a> {
    /// A WSL2 distro Server listener in `0x5348_0000..=0x5348_FFFF`.
    WslDistro { distro: &'a str, channel: &'a str },
    /// A Windows host Server listener in `0x5349_0000..=0x5349_FFFF`.
    WindowsHost { channel: &'a str },
}

impl WslPortScope<'_> {
    /// `(range_start, range_count)` for this scope.
    pub const fn range(self) -> (u32, u32) {
        match self {
            Self::WslDistro { .. } => (WSL_DISTRO_PORT_START, WSL_DISTRO_PORT_COUNT),
            Self::WindowsHost { .. } => (WINDOWS_HOST_PORT_START, WINDOWS_HOST_PORT_COUNT),
        }
    }

    /// Whether `port` lies inside this scope's dedicated range.
    pub const fn contains(self, port: u32) -> bool {
        let (start, count) = self.range();
        port >= start && port < start + count
    }
}

/// Deterministically hashes `scope` into its dedicated 64K vsock port range.
pub fn deterministic_wsl_port(scope: WslPortScope<'_>) -> u32 {
    let mut hasher = blake3::Hasher::new();
    match scope {
        WslPortScope::WslDistro { distro, channel } => {
            hasher.update(b"shaman:wsl-distro-port:v1\0");
            hasher.update(distro.as_bytes());
            hasher.update(b"\0");
            hasher.update(channel.as_bytes());
        }
        WslPortScope::WindowsHost { channel } => {
            hasher.update(b"shaman:windows-host-port:v1\0");
            hasher.update(channel.as_bytes());
        }
    }
    let hash = hasher.finalize();
    let bytes = hash.as_bytes();
    let offset = u32::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    let (start, _) = scope.range();
    start + offset
}

/// Allocates a free vsock port for `scope` by starting at
/// [`deterministic_wsl_port`] and stepping linearly within the scope's range
/// past any port in `used_ports` or rejected by `try_bind` with
/// [`io::ErrorKind::AddrInUse`]. Non-collision bind errors are returned
/// immediately.
pub fn allocate_wsl_port<F>(
    scope: WslPortScope<'_>,
    used_ports: &HashSet<u32>,
    mut try_bind: F,
) -> io::Result<u32>
where
    F: FnMut(u32) -> io::Result<()>,
{
    let (start, count) = scope.range();
    let initial_offset = deterministic_wsl_port(scope) - start;
    for step in 0..count {
        let candidate = start + ((initial_offset + step) % count);
        if used_ports.contains(&candidate) {
            continue;
        }
        match try_bind(candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AddrInUse,
        format!(
            "no free WSL vsock port available in 0x{:08X}..=0x{:08X}",
            start,
            start + count - 1
        ),
    ))
}

/// Collects every `Way::Wsl { port }` recorded on known local Remotes so a
/// newly allocated WSL port avoids colliding with existing pairings.
pub(crate) fn known_wsl_remote_ports(redeemer: &Redeemer) -> HashSet<u32> {
    redeemer
        .records()
        .into_iter()
        .flat_map(|stored| stored.remote.ways)
        .filter_map(|way| match way {
            Way::Wsl { port } => Some(port),
            Way::Direct(_) | Way::Hostname { .. } | Way::Relay(_) | Way::Unknown => None,
        })
        .collect()
}

/// Reads `data_dir/wsl-serving.json`, returning [`WslServingState::default`]
/// when the file does not exist yet.
pub(crate) fn read_wsl_serving_state(data_dir: &Path) -> Result<WslServingState> {
    let path = data_dir.join(WSL_SERVING_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("decode WSL serving state {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(WslServingState::default()),
        Err(error) => {
            Err(error).with_context(|| format!("read WSL serving state {}", path.display()))
        }
    }
}

/// Atomically persists `state` to `data_dir/wsl-serving.json` with owner-only
/// permissions.
pub(crate) fn write_wsl_serving_state(data_dir: &Path, state: &WslServingState) -> Result<()> {
    write_private_json(&data_dir.join(WSL_SERVING_FILE), state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_ports_stay_inside_dedicated_ranges_and_differ_by_scope() {
        let ubuntu_release = deterministic_wsl_port(WslPortScope::WslDistro {
            distro: "Ubuntu-24.04",
            channel: "release",
        });
        let ubuntu_dev = deterministic_wsl_port(WslPortScope::WslDistro {
            distro: "Ubuntu-24.04",
            channel: "dev",
        });
        let debian_release = deterministic_wsl_port(WslPortScope::WslDistro {
            distro: "Debian",
            channel: "release",
        });
        let win_release = deterministic_wsl_port(WslPortScope::WindowsHost { channel: "release" });
        let win_dev = deterministic_wsl_port(WslPortScope::WindowsHost { channel: "dev" });

        assert!((WSL_DISTRO_PORT_START..=WSL_DISTRO_PORT_END).contains(&ubuntu_release));
        assert!((WSL_DISTRO_PORT_START..=WSL_DISTRO_PORT_END).contains(&ubuntu_dev));
        assert!((WSL_DISTRO_PORT_START..=WSL_DISTRO_PORT_END).contains(&debian_release));
        assert!((WINDOWS_HOST_PORT_START..=WINDOWS_HOST_PORT_END).contains(&win_release));
        assert!((WINDOWS_HOST_PORT_START..=WINDOWS_HOST_PORT_END).contains(&win_dev));

        // Stable across repeated calls.
        assert_eq!(
            ubuntu_release,
            deterministic_wsl_port(WslPortScope::WslDistro {
                distro: "Ubuntu-24.04",
                channel: "release",
            })
        );
        assert_ne!(ubuntu_release, ubuntu_dev);
        assert_ne!(ubuntu_release, debian_release);
        assert_ne!(win_release, win_dev);
    }

    #[test]
    fn allocate_wsl_port_steps_linearly_past_used_remotes_and_bind_collisions() {
        let scope = WslPortScope::WslDistro {
            distro: "Ubuntu",
            channel: "release",
        };
        let first = deterministic_wsl_port(scope);
        let second =
            WSL_DISTRO_PORT_START + ((first - WSL_DISTRO_PORT_START + 1) % WSL_DISTRO_PORT_COUNT);
        let third =
            WSL_DISTRO_PORT_START + ((first - WSL_DISTRO_PORT_START + 2) % WSL_DISTRO_PORT_COUNT);

        let used = HashSet::from([first]);
        let mut probed = Vec::new();
        let chosen = allocate_wsl_port(scope, &used, |port| {
            probed.push(port);
            if port == second {
                Err(io::Error::new(io::ErrorKind::AddrInUse, "busy"))
            } else {
                Ok(())
            }
        })
        .unwrap();

        assert_eq!(chosen, third);
        assert_eq!(
            probed,
            vec![second, third],
            "known remote port is skipped before bind probe, and bind AddrInUse steps linearly"
        );
    }

    #[test]
    fn allocate_wsl_port_propagates_non_collision_bind_errors() {
        let scope = WslPortScope::WindowsHost { channel: "release" };
        let error = allocate_wsl_port(scope, &HashSet::new(), |_| {
            Err(io::Error::new(io::ErrorKind::Unsupported, "no vsock"))
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn wsl_serving_state_persists_in_channel_local_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_wsl_serving_state(dir.path()).unwrap(),
            WslServingState::default()
        );
        let state = WslServingState {
            enabled: true,
            port: Some(0x5348_1234),
        };
        write_wsl_serving_state(dir.path(), &state).unwrap();
        assert!(dir.path().join(WSL_SERVING_FILE).exists());
        assert_eq!(read_wsl_serving_state(dir.path()).unwrap(), state);
    }
}
