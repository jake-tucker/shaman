//! Thin `#[cfg(windows)]` OS shim for invoking `wsl.exe` with
//! `CREATE_NO_WINDOW`, `WSL_DISABLE_WARNINGS=1`, `WSL_UTF8=1` (with UTF-16LE
//! fallback parsing), 1:1 `SHAMAN_CHANNEL` propagation, `WSL2_VM_ID`
//! preservation, and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Win32 Job Object
//! anchor supervision (Spec #1034 Section 7; ADR-0103; ADR-0104).

use std::{
    io, mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Stdio,
    ptr,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::{
    io::AsyncWriteExt as _,
    process::{Child, Command},
    sync::oneshot,
};
use windows_sys::Win32::System::{
    JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    },
    Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED},
};

use crate::{
    managed_client::WSL_KEEP_MANUAL_STOP_EXIT_CODE,
    pairing::VmId,
    wsl::{
        host::{
            SpawnedWslAnchor, WslAnchor, WslAnchorExit, WslCommand, WslCommandOutput, WslHost,
            WslHostError, WslHostStatus,
        },
        parse::{
            WslDistroInfo, WslHostVersion, decode_wsl_output, indicates_no_installed_distros,
            indicates_no_running_distros, merge_wslenv, parse_vm_id, parse_wsl_list_verbose,
            parse_wsl_running_quiet, parse_wsl_version,
        },
    },
    wsl_helpers::WSL_KEEP_COMMAND,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process_handle: windows_sys::Win32::Foundation::HANDLE) -> i32;
}

/// Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
///
/// Every process spawned via [`Self::spawn_in_job`] is launched suspended with
/// `CREATE_NO_WINDOW`, assigned to this Job Object before executing a single
/// user-mode instruction, and then resumed. Dropping this handle (or exiting
/// the Windows Server process) immediately terminates every assigned child via
/// the Windows kernel without sending `Manual stop` into WSL2.
pub(crate) struct KillOnCloseJob {
    handle: OwnedHandle,
}

// Win32 Job Object handles are kernel objects safe to assign/close from any thread.
unsafe impl Send for KillOnCloseJob {}
unsafe impl Sync for KillOnCloseJob {}

impl KillOnCloseJob {
    /// Creates a new anonymous Win32 Job Object with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    pub(crate) fn new() -> io::Result<Self> {
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::addr_of!(limits).cast(),
                mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { handle })
    }

    /// Spawns `command` suspended with `CREATE_SUSPENDED | CREATE_NO_WINDOW`,
    /// assigns it to this Job Object, and resumes it atomically.
    pub(crate) fn spawn_in_job(&self, command: &mut Command) -> io::Result<Child> {
        command.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        let mut child = command.spawn()?;
        let process_handle = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("launched child had no Windows process handle"))?;
        if unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process_handle) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.start_kill();
            return Err(error);
        }
        let status = unsafe { NtResumeProcess(process_handle) };
        if status < 0 {
            let _ = child.start_kill();
            return Err(io::Error::other(format!(
                "could not resume WSL anchor process: NTSTATUS {status:#x}"
            )));
        }
        Ok(child)
    }
}

/// Real Windows [`WslHost`] invoking `wsl.exe` with `CREATE_NO_WINDOW` and
/// attaching keepalive anchors to a Server-owned [`KillOnCloseJob`].
pub struct WindowsWslHost {
    channel: String,
    job: StdMutex<Option<Arc<KillOnCloseJob>>>,
}

impl WindowsWslHost {
    pub fn new(channel: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            job: StdMutex::new(None),
        }
    }

    fn ensure_job(&self) -> io::Result<Arc<KillOnCloseJob>> {
        let mut slot = self.job.lock().expect("WSL job lock is not poisoned");
        if let Some(existing) = slot.as_ref() {
            return Ok(existing.clone());
        }
        let created = Arc::new(KillOnCloseJob::new()?);
        *slot = Some(created.clone());
        Ok(created)
    }

    /// Configures a base `wsl.exe` command with `CREATE_NO_WINDOW`,
    /// `WSL_DISABLE_WARNINGS=1`, `WSL_UTF8=1`, 1:1 `SHAMAN_CHANNEL` propagation
    /// via `WSLENV`, and full environment preservation (including `WSL2_VM_ID`
    /// for WSL 2.0.4+ `wslinfo --vm-id`).
    fn base_command(channel: &str, extra_env: &[(String, String)]) -> Command {
        let mut command = Command::new("wsl.exe");
        command.creation_flags(CREATE_NO_WINDOW);
        command.env("WSL_DISABLE_WARNINGS", "1");
        command.env("WSL_UTF8", "1");
        command.env("SHAMAN_CHANNEL", channel);

        let mut wslenv = merge_wslenv(std::env::var("WSLENV").ok().as_deref(), "SHAMAN_CHANNEL/u");
        for (key, value) in extra_env {
            command.env(key, value);
            wslenv = merge_wslenv(Some(&wslenv), &format!("{key}/u"));
        }
        command.env("WSLENV", wslenv);
        command
    }
}

impl Drop for WindowsWslHost {
    fn drop(&mut self) {
        self.release_all_anchors();
    }
}

struct WindowsWslAnchor {
    kill_tx: StdMutex<Option<oneshot::Sender<()>>>,
    terminated_by_supervisor: Arc<AtomicBool>,
}

impl WindowsWslAnchor {
    fn signal_kill(&self) {
        self.terminated_by_supervisor.store(true, Ordering::Release);
        if let Some(tx) = self
            .kill_tx
            .lock()
            .expect("WSL anchor kill lock is not poisoned")
            .take()
        {
            let _ = tx.send(());
        }
    }
}

impl Drop for WindowsWslAnchor {
    fn drop(&mut self) {
        self.signal_kill();
    }
}

#[async_trait::async_trait]
impl WslAnchor for WindowsWslAnchor {
    async fn kill(&self) {
        self.signal_kill();
    }
}

fn map_spawn_error(error: io::Error) -> WslHostError {
    if error.kind() == io::ErrorKind::NotFound {
        WslHostError::Unavailable(
            "wsl.exe was not found on this machine; run `wsl --install` to install WSL2".to_owned(),
        )
    } else {
        WslHostError::CommandFailed(format!("could not launch wsl.exe: {error}"))
    }
}

#[async_trait::async_trait]
impl WslHost for WindowsWslHost {
    fn is_supported(&self) -> bool {
        true
    }

    async fn host_status(&self) -> WslHostStatus {
        let mut command = Self::base_command(&self.channel, &[]);
        command
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = match command.output().await {
            Ok(output) => output,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return WslHostStatus::NotInstalled {
                    detail: "wsl.exe was not found; run `wsl --install`".to_owned(),
                };
            }
            Err(error) => {
                return WslHostStatus::NotInstalled {
                    detail: format!("could not run wsl.exe --version: {error}"),
                };
            }
        };
        let combined = if !output.stdout.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        };
        match parse_wsl_version(combined, output.status.success()) {
            WslHostVersion::Modern { wsl_version, .. } => WslHostStatus::Ready { wsl_version },
            WslHostVersion::LegacyInbox { detail } => {
                let lower = detail.to_ascii_lowercase();
                if lower.contains("not installed")
                    || lower.contains("has not been enabled")
                    || lower.contains("optional component")
                {
                    WslHostStatus::NotInstalled { detail }
                } else {
                    WslHostStatus::LegacyInbox { detail }
                }
            }
        }
    }

    async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
        let mut command = Self::base_command(&self.channel, &[]);
        command
            .args(["--list", "--verbose"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = command.output().await.map_err(map_spawn_error)?;
        let decoded_out = decode_wsl_output(&output.stdout);
        let decoded_err = decode_wsl_output(&output.stderr);
        if !output.status.success() {
            if indicates_no_installed_distros(&decoded_out)
                || indicates_no_installed_distros(&decoded_err)
            {
                return Ok(Vec::new());
            }
            let detail = if !decoded_err.trim().is_empty() {
                decoded_err.trim().to_owned()
            } else if !decoded_out.trim().is_empty() {
                decoded_out.trim().to_owned()
            } else {
                format!("wsl.exe --list --verbose exited with {}", output.status)
            };
            return Err(WslHostError::Unavailable(detail));
        }
        parse_wsl_list_verbose(&output.stdout)
            .map_err(|error| WslHostError::CommandFailed(error.to_string()))
    }

    async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
        let mut command = Self::base_command(&self.channel, &[]);
        command
            .args(["--list", "--running", "--quiet"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = command.output().await.map_err(map_spawn_error)?;
        let decoded_out = decode_wsl_output(&output.stdout);
        let decoded_err = decode_wsl_output(&output.stderr);
        if !output.status.success() {
            if indicates_no_running_distros(&decoded_out)
                || indicates_no_running_distros(&decoded_err)
                || (decoded_out.trim().is_empty() && decoded_err.trim().is_empty())
            {
                return Ok(Vec::new());
            }
            let detail = if !decoded_err.trim().is_empty() {
                decoded_err.trim().to_owned()
            } else {
                decoded_out.trim().to_owned()
            };
            return Err(WslHostError::Unavailable(detail));
        }
        Ok(parse_wsl_running_quiet(&output.stdout))
    }

    async fn query_vm_id(&self, running_distro: &str) -> Result<VmId, WslHostError> {
        let mut command = Self::base_command(&self.channel, &[]);
        // Preserve WSL2_VM_ID in the environment for WSL 2.0.4..2.6.0 `wslinfo --vm-id`.
        command
            .args([
                "-d",
                running_distro,
                "--cd",
                "/",
                "--exec",
                "wslinfo",
                "--vm-id",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = command.output().await.map_err(map_spawn_error)?;
        if !output.status.success() {
            let detail = decode_wsl_output(&output.stderr);
            let detail = if detail.trim().is_empty() {
                decode_wsl_output(&output.stdout)
            } else {
                detail
            };
            return Err(WslHostError::CommandFailed(format!(
                "wslinfo --vm-id in `{running_distro}` failed: {}",
                detail.trim()
            )));
        }
        parse_vm_id(&output.stdout).map_err(|error| WslHostError::CommandFailed(error.to_string()))
    }

    async fn run_command(&self, spec: WslCommand) -> Result<WslCommandOutput, WslHostError> {
        let mut command = Self::base_command(&self.channel, &spec.env);
        command
            .args([
                "-d",
                &spec.distro,
                "--cd",
                &spec.cwd,
                "--exec",
                &spec.program,
            ])
            .args(&spec.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if spec.stdin.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command.spawn().map_err(map_spawn_error)?;
        if let Some(bytes) = spec.stdin
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(&bytes).await.map_err(|error| {
                WslHostError::CommandFailed(format!("write WSL stdin: {error}"))
            })?;
            let _ = stdin.shutdown().await;
            drop(stdin);
        }
        let output = child.wait_with_output().await.map_err(|error| {
            WslHostError::CommandFailed(format!("wait for WSL command: {error}"))
        })?;
        Ok(WslCommandOutput {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    async fn spawn_anchor(
        &self,
        distro: &str,
        linux_executable: &str,
        channel: &str,
    ) -> Result<SpawnedWslAnchor, WslHostError> {
        let job = self.ensure_job().map_err(|error| {
            WslHostError::CommandFailed(format!("create WSL Job Object: {error}"))
        })?;
        let mut command = Self::base_command(channel, &[]);
        command
            .args([
                "-d",
                distro,
                "--cd",
                "/",
                "--exec",
                linux_executable,
                WSL_KEEP_COMMAND,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = job.spawn_in_job(&mut command).map_err(map_spawn_error)?;
        let terminated_by_supervisor = Arc::new(AtomicBool::new(false));
        let (kill_tx, mut kill_rx) = oneshot::channel();
        let (exited_tx, exited_rx) = oneshot::channel();

        let monitor_terminated = terminated_by_supervisor.clone();
        tokio::spawn(async move {
            let exit = tokio::select! {
                _ = &mut kill_rx => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    WslAnchorExit::TerminatedBySupervisor
                }
                status = child.wait() => {
                    if monitor_terminated.load(Ordering::Acquire) {
                        WslAnchorExit::TerminatedBySupervisor
                    } else {
                        match status {
                            Ok(status)
                                if status.code() == Some(i32::from(WSL_KEEP_MANUAL_STOP_EXIT_CODE)) =>
                            {
                                WslAnchorExit::ManualStop
                            }
                            Ok(status) => WslAnchorExit::Abrupt {
                                exit_code: status.code(),
                                detail: None,
                            },
                            Err(error) => WslAnchorExit::Abrupt {
                                exit_code: None,
                                detail: Some(error.to_string()),
                            },
                        }
                    }
                }
            };
            let _ = exited_tx.send(exit);
        });

        Ok(SpawnedWslAnchor {
            handle: Box::new(WindowsWslAnchor {
                kill_tx: StdMutex::new(Some(kill_tx)),
                terminated_by_supervisor,
            }),
            exited: exited_rx,
        })
    }

    fn release_all_anchors(&self) {
        // Dropping the `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` handle terminates
        // every assigned `wsl.exe` anchor immediately via the Windows kernel
        // and never sends `Manual stop` into WSL2.
        let _ = self
            .job
            .lock()
            .expect("WSL job lock is not poisoned")
            .take();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Unignored Windows CI test: host discovery never panics even when WSL2 is
    /// absent or unconfigured on a Windows runner.
    #[tokio::test]
    async fn windows_wsl_host_discovery_never_panics_when_wsl_absent() {
        let host = WindowsWslHost::new("test-ci");
        assert!(host.is_supported());
        let status = host.host_status().await;
        assert!(!matches!(status, WslHostStatus::Unsupported));
        // Neither listing call may panic regardless of host WSL configuration.
        let _ = host.list_distros().await;
        let _ = host.list_running_distros().await;
    }

    /// Unignored Windows CI test: a real `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
    /// Win32 Job Object terminates a real child process as soon as the handle
    /// is dropped.
    #[tokio::test]
    async fn kill_on_close_job_terminates_real_child_on_drop() {
        let job = KillOnCloseJob::new().expect("create Win32 Job Object");
        let mut command = Command::new("ping.exe");
        command
            .args(["-n", "60", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = job
            .spawn_in_job(&mut command)
            .expect("spawn child in KillOnCloseJob");

        // Confirm child stays alive while Job Object handle is held.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            child.try_wait().expect("poll child").is_none(),
            "child should stay running while Job Object handle is held"
        );

        // Drop the Job Object handle — kernel must terminate the 60-second
        // `ping.exe` child immediately (note: Win32 `KILL_ON_JOB_CLOSE`
        // terminates assigned processes with exit code 0, so promptness proves
        // kernel termination).
        let dropped_at = tokio::time::Instant::now();
        drop(job);

        let _status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("child must terminate promptly on Job Object drop")
            .expect("wait on terminated child");
        assert!(
            dropped_at.elapsed() < Duration::from_secs(5),
            "child must exit immediately upon Job Object drop rather than running its 60s sleep"
        );
    }
}
