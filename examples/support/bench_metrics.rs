//! Shared cross-platform process resource measurement (RSS, CPU, FDs/handles,
//! threads) and `unstable-3` scripted relay login helpers for benchmark examples
//! (`pq_workload_harness` and `release_baselines`).

#![allow(dead_code)]

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use shaman_identity::IdentitySigner;
use shaman_pairing::relay::v2::PqDialer;
use shaman_relay::{Identity as RelayIdentity, ScriptedProvider};

/// Logs `signer` in at a local `unstable-3` [`ScriptedProvider`] relay.
pub async fn log_in_v2(
    dialer: &PqDialer,
    relay_addr: &str,
    provider: &ScriptedProvider,
    subject: &str,
    user: &str,
    signer: &IdentitySigner,
    label: &str,
) -> Result<()> {
    let (mut conv, _) = dialer
        .open(relay_addr, signer, Duration::from_secs(10))
        .await
        .map_err(|err| anyhow!("open relay for login ({label}): {err:?}"))?;
    conv.say(&shaman_relay_protocol::v2::ServerMessage::BeginLogin {
        hostname: label.to_owned(),
    })
    .await
    .map_err(|err| anyhow!("BeginLogin ({label}): {err:?}"))?;
    let shaman_relay_protocol::v2::RelayMessage::LoginStarted { user_code, .. } = conv
        .hear()
        .await
        .context("relay closed before LoginStarted")?
    else {
        bail!("expected LoginStarted for {label}");
    };
    if !provider.approve(
        &user_code,
        RelayIdentity {
            subject: subject.to_owned(),
            username: user.to_owned(),
        },
    ) {
        bail!("scripted provider rejected approval for {label}");
    }
    match conv.hear().await {
        Some(shaman_relay_protocol::v2::RelayMessage::LoginDone { .. }) => {}
        other => bail!("expected LoginDone for {label}, got {other:?}"),
    }
    conv.close().await;
    Ok(())
}

pub fn capture_current_rss() -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(sysinfo::Process::memory)
}

#[cfg(unix)]
pub fn capture_cpu_and_peak_rss() -> (Duration, Duration, Option<u64>) {
    // SAFETY: zero-initialized `libc::rusage` passed to `getrusage(RUSAGE_SELF)`.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return (Duration::ZERO, Duration::ZERO, None);
    }
    let tv_to_dur = |tv: libc::timeval| -> Duration {
        let secs = u64::try_from(tv.tv_sec).unwrap_or(0);
        let micros = u32::try_from(tv.tv_usec).unwrap_or(0);
        Duration::new(secs, micros.saturating_mul(1_000))
    };
    let maxrss_raw = u64::try_from(usage.ru_maxrss).ok();
    #[cfg(target_os = "macos")]
    let peak_bytes = maxrss_raw;
    #[cfg(not(target_os = "macos"))]
    let peak_bytes = maxrss_raw.map(|kib| kib.saturating_mul(1024));
    (
        tv_to_dur(usage.ru_utime),
        tv_to_dur(usage.ru_stime),
        peak_bytes,
    )
}

#[cfg(windows)]
pub fn capture_cpu_and_peak_rss() -> (Duration, Duration, Option<u64>) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: valid out pointers to `GetProcessTimes` for the current process.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return (Duration::ZERO, Duration::ZERO, None);
    }
    let ft_to_dur = |ft: FILETIME| -> Duration {
        let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        Duration::from_nanos(ticks.saturating_mul(100))
    };
    (ft_to_dur(user), ft_to_dur(kernel), None)
}

#[cfg(target_os = "linux")]
pub fn capture_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/fd").ok().map(Iterator::count)
}

#[cfg(target_os = "macos")]
pub fn capture_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/dev/fd").ok().map(Iterator::count)
}

#[cfg(windows)]
pub fn capture_open_fd_count() -> Option<usize> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count: u32 = 0;
    // SAFETY: valid out pointer for current process handle count.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    (ok != 0).then_some(count as usize)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn capture_open_fd_count() -> Option<usize> {
    None
}

#[cfg(target_os = "linux")]
pub fn capture_thread_count() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub fn capture_thread_count() -> Option<usize> {
    let out = std::process::Command::new("ps")
        .args(["-M", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let lines = text.lines().count();
    lines.checked_sub(1)
}

#[cfg(windows)]
pub fn capture_thread_count() -> Option<usize> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
    };
    let pid = std::process::id();
    // SAFETY: snapshot handle closed before return; `dwSize` initialized.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut count = 0usize;
        if Thread32First(snap, &mut entry) != 0 {
            loop {
                if entry.th32OwnerProcessID == pid {
                    count += 1;
                }
                if Thread32Next(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        Some(count)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn capture_thread_count() -> Option<usize> {
    None
}
