//! Injectable `WslHost` boundary separating the cross-platform WSL2 supervisor
//! and bootstrapper from the thin Windows `wsl.exe` / Win32 Job Object OS shim
//! (Spec #1034 Sections 7, 9; ADR-0104).

use std::{fmt, sync::Arc};

use tokio::sync::oneshot;

use crate::{pairing::VmId, wsl::parse::WslDistroInfo};

/// Host-level WSL availability / version status discovered via `wsl.exe --version`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslHostStatus {
    /// Modern Store/MSI WSL is installed and ready (`wslinfo --vm-id` available).
    Ready { wsl_version: Option<String> },
    /// WSL is not installed or unavailable on this Windows host.
    NotInstalled { detail: String },
    /// Legacy inbox Windows 10 WSL (`wsl --version` fails; requires `wsl --update`).
    LegacyInbox { detail: String },
    /// Non-Windows platform where WSL host supervision is not supported.
    Unsupported,
}

/// A non-interactive command invocation inside a WSL2 distribution
/// (`wsl.exe -d <distro> --cd <cwd> --exec <program> <args...>`).
#[derive(Clone, Eq, PartialEq)]
pub struct WslCommand {
    pub distro: String,
    /// Linux working directory passed to `--cd` (defaults to `"/"`).
    pub cwd: String,
    /// Linux executable path or command name passed to `--exec`.
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Optional stdin bytes piped to the command (never logged, ADR-0008).
    pub stdin: Option<Vec<u8>>,
    /// Extra environment variables propagated into WSL2 in addition to 1:1
    /// `SHAMAN_CHANNEL`.
    pub env: Vec<(String, String)>,
}

impl WslCommand {
    /// Builds a command running `program` with `args` inside `distro` from `/`.
    pub fn exec(
        distro: impl Into<String>,
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            distro: distro.into(),
            cwd: "/".to_owned(),
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            stdin: None,
            env: Vec::new(),
        }
    }

    /// Attaches stdin bytes (redacted in `Debug` output per ADR-0008).
    pub fn with_stdin(mut self, bytes: Vec<u8>) -> Self {
        self.stdin = Some(bytes);
        self
    }

    /// Propagates an extra environment variable into WSL2.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

impl fmt::Debug for WslCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WslCommand")
            .field("distro", &self.distro)
            .field("cwd", &self.cwd)
            .field("program", &self.program)
            .field("args", &self.args)
            .field(
                "stdin",
                &self
                    .stdin
                    .as_ref()
                    .map(|bytes| format!("<redacted {} bytes>", bytes.len())),
            )
            .field(
                "env_keys",
                &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Captured stdout, stderr, and exit status from [`WslHost::run_command`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WslCommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl WslCommandOutput {
    /// Whether the command exited with code 0.
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// Errors returned by [`WslHost`] operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslHostError {
    /// WSL is unavailable on this host (not installed, disabled, legacy inbox,
    /// or non-Windows).
    Unavailable(String),
    /// The named WSL distribution does not exist.
    DistroNotFound(String),
    /// The recorded Linux executable inside the distro does not exist or could
    /// not be executed (e.g. distro recreated under the same name).
    BinaryMissing {
        distro: String,
        executable: String,
        detail: String,
    },
    /// A `wsl.exe` invocation failed for another OS or runtime reason.
    CommandFailed(String),
}

impl fmt::Display for WslHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(detail) => write!(f, "WSL2 is unavailable: {detail}"),
            Self::DistroNotFound(distro) => {
                write!(f, "WSL2 distribution `{distro}` was not found")
            }
            Self::BinaryMissing {
                distro,
                executable,
                detail,
            } => write!(
                f,
                "Shaman executable `{executable}` is missing inside WSL2 distribution `{distro}`: {detail}"
            ),
            Self::CommandFailed(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for WslHostError {}

/// Reason a supervised `wsl.exe ... <shaman> __wsl-keep` anchor exited.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslAnchorExit {
    /// `__wsl-keep` exited with [`WSL_KEEP_MANUAL_STOP_EXIT_CODE`] (42),
    /// indicating a `Manual stop` was recorded inside WSL2.
    ManualStop,
    /// The anchor was intentionally terminated by the Windows supervisor (on
    /// Remote removal or Windows Server shutdown — never sending `Manual stop`
    /// into WSL2).
    TerminatedBySupervisor,
    /// The anchor exited abruptly (`wsl --shutdown`, `wsl --terminate`, VM
    /// termination, missing binary, or unexpected process exit).
    Abrupt {
        exit_code: Option<i32>,
        detail: Option<String>,
    },
}

/// Handle to one live `wsl.exe ... __wsl-keep` keepalive anchor.
#[async_trait::async_trait]
pub trait WslAnchor: Send + Sync {
    /// Terminates this `wsl.exe` anchor immediately without sending
    /// `Manual stop` into WSL2. Safe to call more than once.
    async fn kill(&self);
}

/// Newly spawned keepalive anchor paired with its exit notification channel.
pub struct SpawnedWslAnchor {
    pub handle: Box<dyn WslAnchor>,
    pub exited: oneshot::Receiver<WslAnchorExit>,
}

/// Injectable host seam for WSL2 discovery, command execution, `VmId` queries,
/// and Win32 Job Object keepalive anchor supervision.
///
/// Production Windows servers use [`super::windows::WindowsWslHost`]; non-Windows
/// production servers use [`UnsupportedWslHost`]; tests inject a scripted fake
/// through [`crate::server::ServerTimings::with_wsl_host`] (no release env-var
/// backdoor).
#[async_trait::async_trait]
pub trait WslHost: Send + Sync {
    /// Whether this host supports WSL2 supervision (`true` on Windows and in
    /// tests injecting a fake host; `false` on macOS/Linux production builds).
    fn is_supported(&self) -> bool;

    /// Checks host-level WSL installation and Store/MSI version (`wsl.exe --version`).
    /// Never wakes a stopped distro or VM.
    async fn host_status(&self) -> WslHostStatus;

    /// Lists installed WSL distributions (`wsl.exe --list --verbose`).
    /// Never wakes a stopped distro or VM.
    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError>;

    /// Lists currently running WSL distribution names (`wsl.exe --list --running --quiet`).
    /// Never wakes a stopped distro or VM.
    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError>;

    /// Queries the active WSL2 utility VM's per-boot `VmId` (`wslinfo --vm-id`)
    /// through an already-running WSL2 distro.
    async fn query_vm_id(&self, running_distro: &str) -> Result<VmId, WslHostError>;

    /// Runs a non-interactive command inside a WSL2 distro with optional stdin
    /// bytes and captured stdout/stderr.
    async fn run_command(&self, command: WslCommand) -> Result<WslCommandOutput, WslHostError>;

    /// Spawns a hidden keepalive anchor
    /// (`wsl.exe -d <distro> --cd / --exec <linux_executable> __wsl-keep`)
    /// attached to the Windows Server's `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
    /// Job Object with 1:1 `SHAMAN_CHANNEL` propagation.
    async fn spawn_anchor(
        &self,
        distro: &str,
        linux_executable: &str,
        channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError>;

    /// Releases the Windows Server's Job Object / terminates every active
    /// anchor owned by this host on Server stop, `Restart`, or `shaman update`.
    /// Never sends `Manual stop` into WSL2.
    fn release_all_anchors(&self) {}
}

/// Platform default [`WslHost`]: `WindowsWslHost` on Windows,
/// [`UnsupportedWslHost`] on macOS and Linux.
pub fn platform_wsl_host(channel: impl Into<String>) -> Arc<dyn WslHost> {
    #[cfg(windows)]
    {
        Arc::new(super::windows::WindowsWslHost::new(channel))
    }
    #[cfg(not(windows))]
    {
        let _ = channel.into();
        Arc::new(UnsupportedWslHost)
    }
}

/// Non-Windows [`WslHost`] stub reporting WSL as unsupported.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnsupportedWslHost;

#[async_trait::async_trait]
impl WslHost for UnsupportedWslHost {
    fn is_supported(&self) -> bool {
        false
    }

    async fn host_status(&self) -> WslHostStatus {
        WslHostStatus::Unsupported
    }

    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
        Err(WslHostError::Unavailable(
            "WSL2 is only supported on Windows".to_owned(),
        ))
    }

    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
        Err(WslHostError::Unavailable(
            "WSL2 is only supported on Windows".to_owned(),
        ))
    }

    async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
        Err(WslHostError::Unavailable(
            "WSL2 is only supported on Windows".to_owned(),
        ))
    }

    async fn run_command(&self, _command: WslCommand) -> Result<WslCommandOutput, WslHostError> {
        Err(WslHostError::Unavailable(
            "WSL2 is only supported on Windows".to_owned(),
        ))
    }

    async fn spawn_anchor(
        &self,
        _distro: &str,
        _linux_executable: &str,
        _channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError> {
        Err(WslHostError::Unavailable(
            "WSL2 is only supported on Windows".to_owned(),
        ))
    }
}
