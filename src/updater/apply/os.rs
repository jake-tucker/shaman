//! What an apply asks of each OS by name (ADR-0100): exchanging a macOS app bundle in one step and telling Launch
//! Services it changed, how much room a disk has, which processes run an executable and whether one still runs,
//! asking a desktop app's window to close, and starting the desktop app again on its own.
//!
//! Only the standard library, `libc` and `windows-sys` are used here, so this compiles for every platform on its own.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::Command,
};

/// Exchanges what stands at `a` and at `b` in one step, as macOS's `renamex_np(RENAME_SWAP)` does; anywhere else, and
/// on a macOS volume that cannot, [`io::ErrorKind::Unsupported`].
pub(crate) fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let (a, b) = (c_path(a)?, c_path(b)?);
        // SAFETY: both paths are NUL-terminated and live across the call.
        if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL)) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, error));
        }
        Err(error)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (a, b);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Tells Launch Services and the Dock the app bundle at `bundle` changed, by setting its times to now through
/// `futimes` on the bundle itself, never on what a link there points to. Nothing elsewhere.
pub(crate) fn touch_bundle(bundle: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let path = c_path(bundle)?;
        // SAFETY: `path` is NUL-terminated; the descriptor is closed below.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_SYMLINK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is open; a null `times` sets both to now.
        let touched = unsafe { libc::futimes(fd, std::ptr::null()) };
        let error = io::Error::last_os_error();
        // SAFETY: `fd` was opened above and is closed once.
        unsafe { libc::close(fd) };
        if touched == 0 { Ok(()) } else { Err(error) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bundle;
        Ok(())
    }
}

#[cfg(unix)]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

/// How many bytes this user may still write on the disk holding `directory`.
pub(crate) fn available_space(directory: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let path = c_path(directory)?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` is NUL-terminated and `stat` is room for the one `statvfs` fills.
        if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `statvfs` succeeded, so it filled `stat`.
        let stat = unsafe { stat.assume_init() };
        #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
        Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = directory
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available = 0u64;
        // SAFETY: `wide` is NUL-terminated; the totals not wanted may be null.
        let succeeded = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if succeeded == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(available)
    }
}

/// Whether two paths name one file, as the OS compares them: case aside on Windows and macOS.
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// The processes running the executable at the canonical path `exe`, but this one.
pub(crate) fn processes_running(exe: &Path) -> Vec<u32> {
    let own = std::process::id();
    running_executables()
        .into_iter()
        .filter(|(pid, path)| *pid != own && same_path(path, exe))
        .map(|(pid, _)| pid)
        .collect()
}

/// Every process this user may see and the executable it runs, as `proc_listallpids` and `proc_pidpath` name them.
#[cfg(target_os = "macos")]
fn running_executables() -> Vec<(u32, PathBuf)> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a null buffer asks only how many there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    // Room for some started since.
    let mut pids = vec![0 as libc::pid_t; count as usize + 64];
    let bytes = (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
    // SAFETY: `pids` has room for `bytes` bytes.
    let found = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if found <= 0 {
        return Vec::new();
    }
    pids.truncate(found as usize);
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    pids.into_iter()
        .filter(|pid| *pid > 0)
        .filter_map(|pid| {
            // SAFETY: `path` has room for the size given.
            let length =
                unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
            (length > 0).then(|| {
                let exe = std::ffi::OsStr::from_bytes(&path[..length as usize]);
                (pid as u32, PathBuf::from(exe))
            })
        })
        .collect()
}

/// Every process and the executable it runs, as `/proc/<pid>/exe` names it; an executable replaced since it was
/// started reads as it was named.
#[cfg(all(unix, not(target_os = "macos")))]
fn running_executables() -> Vec<(u32, PathBuf)> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let exe = std::fs::read_link(entry.path().join("exe")).ok()?;
            let bytes = exe.as_os_str().as_bytes();
            let exe = match bytes.strip_suffix(b" (deleted)") {
                Some(named) => PathBuf::from(std::ffi::OsString::from_vec(named.to_vec())),
                None => exe,
            };
            Some((pid, exe))
        })
        .collect()
}

/// Every process this user may ask about and the executable it runs, as a Toolhelp snapshot and
/// `QueryFullProcessImageNameW` name them.
#[cfg(windows)]
fn running_executables() -> Vec<(u32, PathBuf)> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
    };
    // SAFETY: a snapshot of every process; closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut pids = Vec::new();
    // SAFETY: zeroed is a valid PROCESSENTRY32W once its size is set.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: `snapshot` is open and `entry` sized.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        pids.push(entry.th32ProcessID);
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(snapshot) };
    pids.into_iter()
        .filter(|pid| *pid != 0)
        .filter_map(|pid| {
            // SAFETY: a handle only to query; closed below.
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if process.is_null() {
                return None;
            }
            let mut name = vec![0u16; 32_768];
            let mut length = name.len() as u32;
            // SAFETY: `name` has room for `length` characters.
            let named = unsafe {
                QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    name.as_mut_ptr(),
                    &mut length,
                )
            } != 0;
            // SAFETY: opened above, closed once.
            unsafe { CloseHandle(process) };
            named.then(|| {
                (
                    pid,
                    PathBuf::from(std::ffi::OsString::from_wide(&name[..length as usize])),
                )
            })
        })
        .collect()
}

/// Whether the process `pid` is still running.
pub(crate) fn is_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only asks whether the process may be signalled.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return !is_zombie(pid);
        }
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        // SAFETY: a handle only to query; closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return false;
        }
        let mut code = 0u32;
        // SAFETY: `process` is open.
        let asked = unsafe { GetExitCodeProcess(process, &mut code) } != 0;
        // SAFETY: opened above, closed once.
        unsafe { CloseHandle(process) };
        asked && code == STILL_ACTIVE as u32
    }
}

/// Whether `pid` has exited and waits only to be collected by its parent, which is no longer running.
#[cfg(target_os = "linux")]
fn is_zombie(pid: libc::pid_t) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .map(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
        .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn is_zombie(pid: libc::pid_t) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is room for the one `proc_pidinfo` fills.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        // A process of this user's that answers a signal but tells nothing of itself has exited, and waits only to be
        // collected.
        if read != size {
            return true;
        }
        // SAFETY: filled whole above.
        let info = unsafe { info.assume_init() };
        #[allow(clippy::unnecessary_cast)]
        let zombie = info.pbi_status == libc::SZOMB as u32;
        zombie
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        false
    }
}

/// Asks the desktop app running as `pid` to close, as its user closing it would: `SIGTERM` on Unix, which the app
/// takes as a request to quit, and on Windows `WM_CLOSE` to each of its windows. Never anything that cannot be
/// refused.
pub(crate) fn ask_to_close(pid: u32) {
    #[cfg(unix)]
    {
        if let Ok(pid) = libc::pid_t::try_from(pid) {
            // SAFETY: a polite signal, which the process may handle as it likes.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::{
            Win32::{
                Foundation::{HWND, LPARAM},
                UI::WindowsAndMessaging::{
                    EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
                },
            },
            core::BOOL,
        };
        unsafe extern "system" fn close_if_owned(window: HWND, pid: LPARAM) -> BOOL {
            let mut owner = 0u32;
            // SAFETY: `window` is one EnumWindows handed over.
            unsafe { GetWindowThreadProcessId(window, &mut owner) };
            if owner as LPARAM == pid {
                // SAFETY: a polite request the window may refuse.
                unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            }
            1
        }
        // SAFETY: the callback reads only the pid it is handed.
        unsafe { EnumWindows(Some(close_if_owned), pid as LPARAM) };
    }
}

/// The variables a Linux desktop app needs to reach its user's graphical session.
#[cfg(all(unix, not(target_os = "macos")))]
const GUI_VARIABLES: [&str; 4] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Starts the desktop app again, detached from this process so it outlives it: on macOS by `open`ing its bundle, as
/// Finder would; on Windows in a process group of its own and, where the job this runs in allows, out of that job;
/// on Linux in a session of its own, in the graphical session `gui_env` names, and not at all where it names none.
/// `extra_env` is given to it besides.
pub(crate) fn relaunch_desktop(
    target: &Path,
    gui_env: &HashMap<String, String>,
    extra_env: &[(String, String)],
) -> io::Result<Relaunch> {
    #[cfg(target_os = "macos")]
    {
        let _ = gui_env;
        relaunch_macos(target, extra_env)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = gui_env;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let spawn = |flags: u32| {
            let mut command = Command::new(target);
            command
                .envs(extra_env.iter().map(|(key, value)| (key, value)))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(flags);
            command.spawn()
        };
        match spawn(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB) {
            Ok(_) => Ok(Relaunch::Started),
            // A job that allows no breaking away refuses the flag; the app starts within it instead.
            Err(_) => spawn(CREATE_NEW_PROCESS_GROUP).map(|_| Relaunch::Started),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::process::CommandExt;
        let graphical = |name: &str| {
            gui_env
                .get(name)
                .cloned()
                .or_else(|| std::env::var(name).ok())
                .filter(|value| !value.is_empty())
        };
        if graphical("DISPLAY").is_none() && graphical("WAYLAND_DISPLAY").is_none() {
            return Ok(Relaunch::Headless);
        }
        let mut command = Command::new(target);
        for name in GUI_VARIABLES {
            if let Some(value) = graphical(name) {
                command.env(name, value);
            }
        }
        command
            .envs(extra_env.iter().map(|(key, value)| (key, value)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: `setsid` is async-signal-safe and touches nothing of the parent's.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        command.spawn().map(|_| Relaunch::Started)
    }
}

/// What tells the file at `path` from every other while anything holds it: its volume, and its number there, which ReFS
/// and Dev Drives give 128 bits of. A link is told as itself, not as what it leads to. Every path the one file is linked
/// at answers alike.
#[cfg(windows)]
pub(crate) fn file_id(path: &Path) -> io::Result<(u64, u128)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut told = FILE_ID_INFO::default();
    // SAFETY: the file is open for as long as this asks of it, and `told` is what it fills in, all of it.
    let whole = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut told).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if whole != 0 {
        return Ok((
            told.VolumeSerialNumber,
            u128::from_le_bytes(told.FileId.Identifier),
        ));
    }
    // A FAT volume, or a share of an older server, gives 64 bits and no more.
    let mut told = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: as above.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut told) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        told.dwVolumeSerialNumber.into(),
        u128::from(told.nFileIndexHigh) << 32 | u128::from(told.nFileIndexLow),
    ))
}

/// What came of starting the desktop app again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Relaunch {
    Started,
    /// No graphical session to start it in.
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    Headless,
}

/// How long macOS relaunch waits for Launch Services to finish clearing an exited app's registration before falling
/// back to `open -n`. In practice `runningboardd` / `launchservicesd` drops the exited process within ~50–100 ms.
#[cfg(target_os = "macos")]
const MACOS_RELAUNCH_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Initial pause before retrying `/usr/bin/open` after Launch Services `procNotFound` (`-600`), increasing by this
/// amount up to [`MACOS_RELAUNCH_MAX_STEP`].
#[cfg(target_os = "macos")]
const MACOS_RELAUNCH_STEP: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(target_os = "macos")]
const MACOS_RELAUNCH_MAX_STEP: std::time::Duration = std::time::Duration::from_millis(200);

#[cfg(target_os = "macos")]
fn relaunch_macos(target: &Path, extra_env: &[(String, String)]) -> io::Result<Relaunch> {
    relaunch_macos_with(
        MACOS_RELAUNCH_PATIENCE,
        MACOS_RELAUNCH_STEP,
        MACOS_RELAUNCH_MAX_STEP,
        |new_instance| run_open(target, extra_env, new_instance),
        std::thread::sleep,
    )
}

#[cfg(target_os = "macos")]
fn run_open(
    target: &Path,
    extra_env: &[(String, String)],
    new_instance: bool,
) -> io::Result<std::process::Output> {
    let mut command = Command::new("/usr/bin/open");
    if new_instance {
        command.arg("-n");
    }
    for (key, value) in extra_env {
        command.arg("--env").arg(format!("{key}={value}"));
    }
    command
        .arg(target)
        .stdin(std::process::Stdio::null())
        .output()
}

/// Whether `open`'s stderr reports macOS Launch Services `procNotFound` (`-600`), which happens when `kill(pid, 0)`
/// already sees the old app gone while Launch Services still holds its entry and tries to send it a reopen event.
#[cfg(target_os = "macos")]
fn is_launch_services_proc_not_found(stderr: &str) -> bool {
    stderr.contains("error -600") || stderr.contains("Code=-600") || stderr.contains("procNotFound")
}

#[cfg(target_os = "macos")]
fn open_error(status: std::process::ExitStatus, stderr: &str) -> io::Error {
    let detail = stderr.trim();
    if detail.is_empty() {
        io::Error::other(format!("open exited with {status}"))
    } else {
        io::Error::other(format!("open exited with {status}: {detail}"))
    }
}

/// Opens a macOS app bundle through `open`, retrying across the brief window where `kill(pid, 0)` already reports the
/// old app gone while Launch Services has not yet removed its registration (`-600` / `procNotFound`). If `procNotFound`
/// still persists past `patience`, tries `open -n` once so Launch Services launches a fresh instance instead of
/// targeting the dead process.
#[cfg(target_os = "macos")]
fn relaunch_macos_with(
    patience: std::time::Duration,
    initial_step: std::time::Duration,
    max_step: std::time::Duration,
    mut run: impl FnMut(bool) -> io::Result<std::process::Output>,
    mut sleep: impl FnMut(std::time::Duration),
) -> io::Result<Relaunch> {
    let mut waited = std::time::Duration::ZERO;
    let mut step = initial_step;
    loop {
        let output = run(false)?;
        if output.status.success() {
            return Ok(Relaunch::Started);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !is_launch_services_proc_not_found(&stderr) {
            return Err(open_error(output.status, &stderr));
        }
        let pause = step.min(patience.saturating_sub(waited));
        if waited >= patience || pause.is_zero() {
            let output = run(true)?;
            if output.status.success() {
                return Ok(Relaunch::Started);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(open_error(output.status, &stderr));
        }
        sleep(pause);
        waited = waited.saturating_add(pause);
        step = step.saturating_add(initial_step).min(max_step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_running_and_one_long_gone_is_not() {
        assert!(is_running(std::process::id()));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--help")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!is_running(pid));
    }

    /// A child process ended and collected however the test that started it ends.
    struct Ended(std::process::Child);

    impl Drop for Ended {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_running_executable_is_found_by_its_path_and_this_process_is_left_out() {
        let exe = dunce::canonicalize(std::env::current_exe().unwrap()).unwrap();
        assert!(!processes_running(&exe).contains(&std::process::id()));
        let child = Ended(
            std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "updater::apply::os::tests::waits_to_be_found",
                    "--ignored",
                ])
                .env("SHAMAN_OS_TEST_WAIT", "1")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !processes_running(&exe).contains(&child.0.id()) {
            assert!(
                std::time::Instant::now() < deadline,
                "never found the child"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Run by the test above as a process of its own, to be found running.
    #[test]
    #[ignore = "run only as the child of another test"]
    fn waits_to_be_found() {
        if std::env::var_os("SHAMAN_OS_TEST_WAIT").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn there_is_room_on_the_disk_a_temporary_directory_is_on() {
        let directory = tempfile::tempdir().unwrap();
        assert!(available_space(directory.path()).unwrap() > 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn two_folders_are_exchanged_in_one_step() {
        let directory = tempfile::tempdir().unwrap();
        let (a, b) = (directory.path().join("a"), directory.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(a.join("which"), b"a").unwrap();
        std::fs::write(b.join("which"), b"b").unwrap();
        exchange(&a, &b).unwrap();
        assert_eq!(std::fs::read(a.join("which")).unwrap(), b"b");
        assert_eq!(std::fs::read(b.join("which")).unwrap(), b"a");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn touching_a_bundle_sets_its_times_to_now() {
        let directory = tempfile::tempdir().unwrap();
        let bundle = directory.path().join("Shaman.app");
        std::fs::create_dir(&bundle).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::open(&bundle)
            .unwrap()
            .set_modified(old)
            .unwrap();
        touch_bundle(&bundle).unwrap();
        let modified = std::fs::metadata(&bundle).unwrap().modified().unwrap();
        assert!(modified > old + std::time::Duration::from_secs(60));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn relaunch_surfaces_open_stderr_when_a_bundle_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("Missing.app");
        let error = relaunch_desktop(&missing, &HashMap::new(), &[]).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("open exited with"), "{message}");
        assert!(message.contains("does not exist"), "{message}");
    }

    #[cfg(target_os = "macos")]
    fn fake_open_output(code: i32, stderr: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn relaunch_retries_when_launch_services_still_holds_the_exited_app() {
        use std::time::Duration;
        let mut calls = Vec::new();
        let mut pauses = Vec::new();
        let result = relaunch_macos_with(
            Duration::from_millis(500),
            Duration::from_millis(50),
            Duration::from_millis(200),
            |new_instance| {
                calls.push(new_instance);
                if calls.len() < 3 {
                    Ok(fake_open_output(
                        1,
                        "_LSOpenURLsWithCompletionHandler() failed with error -600.\n",
                    ))
                } else {
                    Ok(fake_open_output(0, ""))
                }
            },
            |pause| pauses.push(pause),
        );
        assert_eq!(result.unwrap(), Relaunch::Started);
        assert_eq!(calls, vec![false, false, false]);
        assert_eq!(
            pauses,
            vec![Duration::from_millis(50), Duration::from_millis(100)]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn relaunch_falls_back_to_a_new_instance_when_proc_not_found_persists() {
        use std::time::Duration;
        let mut calls = Vec::new();
        let mut pauses = Vec::new();
        let result = relaunch_macos_with(
            Duration::from_millis(200),
            Duration::from_millis(50),
            Duration::from_millis(100),
            |new_instance| {
                calls.push(new_instance);
                if new_instance {
                    Ok(fake_open_output(0, ""))
                } else {
                    Ok(fake_open_output(
                        1,
                        "LSOpenURLsWithCompletionHandler() failed with error -600.\n",
                    ))
                }
            },
            |pause| pauses.push(pause),
        );
        assert_eq!(result.unwrap(), Relaunch::Started);
        assert_eq!(calls, vec![false, false, false, false, true]);
        assert_eq!(
            pauses,
            vec![
                Duration::from_millis(50),
                Duration::from_millis(100),
                Duration::from_millis(50),
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn relaunch_does_not_retry_unrelated_open_failures_even_with_minus_600_in_path() {
        use std::time::Duration;
        let mut calls = Vec::new();
        let mut pauses = Vec::new();
        let error = relaunch_macos_with(
            Duration::from_secs(2),
            Duration::from_millis(50),
            Duration::from_millis(200),
            |new_instance| {
                calls.push(new_instance);
                Ok(fake_open_output(
                    1,
                    "The file /tmp/run-600/Shaman.app does not exist.\n",
                ))
            },
            |pause| pauses.push(pause),
        )
        .unwrap_err();
        assert_eq!(calls, vec![false]);
        assert!(pauses.is_empty());
        assert!(
            error
                .to_string()
                .contains("The file /tmp/run-600/Shaman.app does not exist."),
            "{error}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn relaunch_propagates_stderr_when_new_instance_fallback_also_fails() {
        use std::time::Duration;
        let mut calls = Vec::new();
        let error = relaunch_macos_with(
            Duration::from_millis(50),
            Duration::from_millis(50),
            Duration::from_millis(50),
            |new_instance| {
                calls.push(new_instance);
                if new_instance {
                    Ok(fake_open_output(1, "The application cannot be opened.\n"))
                } else {
                    Ok(fake_open_output(
                        1,
                        "NSOSStatusErrorDomain Code=-600 \"procNotFound\"\n",
                    ))
                }
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(calls, vec![false, false, true]);
        assert!(
            error
                .to_string()
                .contains("The application cannot be opened."),
            "{error}"
        );
    }
}
