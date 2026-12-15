//! Windows WSL2 supervision, `WslHost` boundary, cross-platform parsers,
//! channel-local distro record store, lazy wake gate, and zero-wake `VmId`
//! watcher (Spec #1034 Section 7; ADR-0103; ADR-0104).

pub mod bootstrap;
pub mod delivery;
pub mod host;
pub mod parse;
pub mod records;
pub mod supervisor;
#[cfg(windows)]
pub(crate) mod windows;

pub use crate::pairing::VmId;
pub use bootstrap::{WslService, WslServiceError};
pub use delivery::WSL_BINARY_ENV;
pub use host::{
    SpawnedWslAnchor, UnsupportedWslHost, WslAnchor, WslAnchorExit, WslCommand, WslCommandOutput,
    WslHost, WslHostError, WslHostStatus, platform_wsl_host,
};
pub use parse::{
    LinuxArch, LinuxPreflight, LinuxPreflightError, MIN_GLIBC_AARCH64, MIN_GLIBC_X86_64,
    WslDistroInfo, WslDistroRunState, WslHostVersion, decode_wsl_output,
    indicates_no_installed_distros, indicates_no_running_distros, merge_wslenv,
    parse_linux_preflight, parse_vm_id, parse_wsl_list_verbose, parse_wsl_running_quiet,
    parse_wsl_version,
};
pub use records::{WSL_DISTROS_FILE, WslDistroRecord, WslDistroStore};
pub use supervisor::{
    WakeDemand, WslServingBridge, WslSupervisor, WslSupervisorTimings, WslWakeError, WslWakeState,
};
