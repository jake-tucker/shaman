//! Actionable diagnostics and sandboxed launch smoke-checks for the managed preview browser.
//!
//! Shaman keeps Chromium sandboxed and never silently disables sandboxing. When
//! a host is unsupported, permissions prevent execution, system libraries are
//! missing, or the OS sandbox cannot initialize, diagnostics report the exact
//! failure category, concrete remedies, and note that Mermaid diagrams and
//! ordinary Markdown remain available.

use std::{
    ffi::OsString,
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{
    manifest::{BrowserPlatform, HostSpec, UnsupportedHost},
    store::{InstalledBrowser, InstalledState, PREVIEW_BROWSER_DIR},
};

/// Default timeout for a sandboxed browser smoke-check launch.
pub const DEFAULT_LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);

/// DOM marker written by JavaScript during the sandboxed launch smoke-check.
pub const SMOKE_PROBE_MARKER: &str = "shaman-sandbox-ok";

/// Fallback note included whenever the managed preview browser cannot run.
pub const FALLBACK_NOTE: &str =
    "Mermaid diagrams and ordinary Markdown remain available without the preview browser.";

/// Flags that weaken or disable Chromium's sandbox and must never be passed.
pub const FORBIDDEN_SANDBOX_FLAGS: [&str; 6] = [
    "--no-sandbox",
    "--disable-setuid-sandbox",
    "--disable-seccomp-filter-sandbox",
    "--disable-namespace-sandbox",
    "--allow-no-sandbox-job",
    "--no-zygote",
];

/// High-level diagnostic failure category.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    UnsupportedHost,
    NotInstalled,
    CorruptInstallation,
    PermissionsError,
    MissingSystemDependencies,
    SandboxUnavailable,
    LaunchTimedOut,
    LaunchFailed,
}

/// Outcome of an individual diagnostic step.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Skipped,
}

/// One step in a [`DiagnosticReport`].
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct DiagnosticCheck {
    pub name: String,
    pub status: CheckStatus,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

/// Actionable failure summary attached when `DiagnosticReport::ready` is `false`.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct DiagnosticProblem {
    pub kind: DiagnosticKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_dependencies: Vec<String>,
    pub remedies: Vec<String>,
    pub fallback_note: String,
}

/// Host summary included in a diagnostic report.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct HostReport {
    pub os: String,
    pub arch: String,
    pub platform: Option<BrowserPlatform>,
}

/// Installed browser details included in a diagnostic report.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct InstalledBrowserInfo {
    pub version: String,
    pub platform: BrowserPlatform,
    pub install_dir: PathBuf,
    pub executable_path: PathBuf,
    pub archive_sha256: String,
    pub verified: bool,
}

impl From<&InstalledBrowser> for InstalledBrowserInfo {
    fn from(browser: &InstalledBrowser) -> Self {
        Self {
            version: browser.version.clone(),
            platform: browser.platform,
            install_dir: browser.install_dir.clone(),
            executable_path: browser.executable_path.clone(),
            archive_sha256: browser.archive_sha256.clone(),
            verified: true,
        }
    }
}

/// Complete diagnostic result for a server's managed preview browser.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct DiagnosticReport {
    pub ready: bool,
    pub host: HostReport,
    pub data_dir: PathBuf,
    pub pinned_version: String,
    pub installed: Option<InstalledBrowserInfo>,
    pub checks: Vec<DiagnosticCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<DiagnosticProblem>,
}

impl DiagnosticReport {
    /// Renders a concise, plain-text report suitable for standard output.
    pub fn format_human(&self) -> String {
        let mut out = String::new();
        let state = if self.ready { "ready" } else { "not ready" };
        let _ = writeln!(out, "Preview browser: {state}");
        match self.host.platform {
            Some(platform) => {
                let _ = writeln!(
                    out,
                    "Host: {}/{} (platform: {platform})",
                    self.host.os, self.host.arch
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "Host: {}/{} (unsupported)",
                    self.host.os, self.host.arch
                );
            }
        }
        let _ = writeln!(out, "Pinned version: {}", self.pinned_version);
        let _ = writeln!(out, "Data directory: {}", self.data_dir.display());
        if let Some(installed) = &self.installed {
            let _ = writeln!(out, "Executable: {}", installed.executable_path.display());
        }

        if !self.checks.is_empty() {
            let _ = writeln!(out, "\nChecks:");
            for check in &self.checks {
                let badge = match check.status {
                    CheckStatus::Pass => "PASS",
                    CheckStatus::Fail => "FAIL",
                    CheckStatus::Skipped => "SKIP",
                };
                let _ = writeln!(out, "  [{badge}] {}: {}", check.name, check.summary);
                if let Some(details) = &check.details {
                    for line in details.lines() {
                        let _ = writeln!(out, "         {line}");
                    }
                }
            }
        }

        if let Some(problem) = &self.problem {
            let _ = writeln!(out, "\nProblem: {}", problem.summary);
            if !problem.missing_dependencies.is_empty() {
                let _ = writeln!(
                    out,
                    "Missing dependencies: {}",
                    problem.missing_dependencies.join(", ")
                );
            }
            if !problem.remedies.is_empty() {
                let _ = writeln!(out, "\nHow to fix:");
                for remedy in &problem.remedies {
                    let _ = writeln!(out, "  - {remedy}");
                }
            }
            let _ = writeln!(out, "\nNote: {}", problem.fallback_note);
        }

        out
    }
}

/// Permissions problem discovered while checking storage or executable permissions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PermissionsFailure {
    pub path: PathBuf,
    pub reason: String,
    pub noexec: bool,
}

/// Result of a successful sandboxed browser launch smoke-check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SmokeCheckSuccess {
    pub elapsed: Duration,
}

/// Classified failure from attempting to launch Chrome Headless Shell with sandboxing enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchFailure {
    Permissions {
        reason: String,
        noexec: bool,
    },
    MissingSystemDependencies {
        missing: Vec<String>,
        details: String,
    },
    SandboxUnavailable {
        reason: String,
        details: String,
    },
    TimedOut(Duration),
    Failed {
        exit_code: Option<i32>,
        stderr: String,
    },
}

/// Injectable environment & launch probe so ordinary tests verify diagnostic
/// behaviour without spawning a real browser, while production runs real checks.
#[async_trait]
pub trait BrowserProbe: Send + Sync {
    /// Checks whether the storage root (or nearest existing ancestor) is accessible
    /// and whether an installed executable has appropriate execute permissions.
    async fn check_permissions(
        &self,
        data_dir: &Path,
        executable: Option<&Path>,
    ) -> Result<(), PermissionsFailure>;

    /// Inspects shared library / OS runtime dependencies for `executable`.
    async fn check_system_dependencies(
        &self,
        executable: &Path,
        host: &HostSpec,
    ) -> Result<(), Vec<String>>;

    /// Runs a real sandboxed launch smoke-check of `executable`.
    async fn smoke_check_sandboxed(
        &self,
        executable: &Path,
        host: &HostSpec,
        timeout: Duration,
    ) -> Result<SmokeCheckSuccess, LaunchFailure>;
}

/// Builds the command-line arguments for a sandboxed Chrome Headless Shell
/// smoke-check. Never includes `--no-sandbox` or any sandbox-disabling flag.
pub fn sandboxed_smoke_args(user_data_dir: &Path) -> Vec<OsString> {
    let mut user_data_arg = OsString::from("--user-data-dir=");
    user_data_arg.push(user_data_dir.as_os_str());
    let probe_url = format!(
        "data:text/html,<!doctype html><div id=shaman-probe></div><script>document.getElementById('shaman-probe').textContent='{SMOKE_PROBE_MARKER}'</script>"
    );
    vec![
        user_data_arg,
        OsString::from("--disable-gpu"),
        OsString::from("--no-first-run"),
        OsString::from("--no-default-browser-check"),
        OsString::from("--disable-background-networking"),
        OsString::from("--disable-breakpad"),
        OsString::from("--disable-component-update"),
        OsString::from("--disable-extensions"),
        OsString::from("--disable-sync"),
        OsString::from("--disable-dev-shm-usage"),
        OsString::from("--dump-dom"),
        OsString::from(probe_url),
    ]
}

/// Production [`BrowserProbe`] that inspects host permissions, Linux shared
/// libraries, and performs a real sandboxed launch of `chrome-headless-shell`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealBrowserProbe;

#[async_trait]
impl BrowserProbe for RealBrowserProbe {
    async fn check_permissions(
        &self,
        data_dir: &Path,
        executable: Option<&Path>,
    ) -> Result<(), PermissionsFailure> {
        let storage_root = data_dir.join(PREVIEW_BROWSER_DIR);
        let executable = executable.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            check_storage_permissions(&storage_root)?;
            if let Some(exe) = executable {
                check_executable_permissions(&exe)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| PermissionsFailure {
            path: data_dir.to_path_buf(),
            reason: error.to_string(),
            noexec: false,
        })?
    }

    async fn check_system_dependencies(
        &self,
        executable: &Path,
        host: &HostSpec,
    ) -> Result<(), Vec<String>> {
        if !host.is_linux() || !cfg!(target_os = "linux") {
            return Ok(());
        }
        let executable = executable.to_path_buf();
        let mut command = tokio::process::Command::new("ldd");
        command
            .arg(&executable)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(5), command.output()).await
        else {
            return Ok(());
        };
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let missing = parse_ldd_missing(&combined);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        }
    }

    async fn smoke_check_sandboxed(
        &self,
        executable: &Path,
        host: &HostSpec,
        timeout: Duration,
    ) -> Result<SmokeCheckSuccess, LaunchFailure> {
        let profile = tempfile::tempdir().map_err(|error| LaunchFailure::Permissions {
            reason: format!("could not create temporary browser profile directory: {error}"),
            noexec: false,
        })?;

        let args = sandboxed_smoke_args(profile.path());
        let mut command = tokio::process::Command::new(executable);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let started = Instant::now();
        let output = match tokio::time::timeout(timeout, command.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => {
                return Err(classify_spawn_error(executable, error));
            }
            Err(_) => {
                return Err(LaunchFailure::TimedOut(timeout));
            }
        };
        let elapsed = started.elapsed();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        if output.status.success() && stdout.contains(SMOKE_PROBE_MARKER) {
            return Ok(SmokeCheckSuccess { elapsed });
        }

        Err(classify_launch_failure(
            host,
            output.status.code(),
            &stderr,
            &stdout,
        ))
    }
}

fn check_storage_permissions(storage_root: &Path) -> Result<(), PermissionsFailure> {
    let probe_dir = nearest_existing_dir(storage_root).ok_or_else(|| PermissionsFailure {
        path: storage_root.to_path_buf(),
        reason: "no existing parent directory found for Shaman data directory".to_owned(),
        noexec: false,
    })?;

    if let Err(error) = fs::read_dir(&probe_dir) {
        return Err(PermissionsFailure {
            path: probe_dir,
            reason: error.to_string(),
            noexec: false,
        });
    }

    // Verify write permission non-destructively when the preview-browser directory already exists.
    if storage_root.is_dir() {
        let probe_file =
            storage_root.join(format!(".diag-write-{}", uuid::Uuid::new_v4().simple()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_file)
        {
            Ok(file) => {
                drop(file);
                let _ = fs::remove_file(&probe_file);
            }
            Err(error) => {
                return Err(PermissionsFailure {
                    path: storage_root.to_path_buf(),
                    reason: error.to_string(),
                    noexec: false,
                });
            }
        }
    }

    Ok(())
}

fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut current = Some(path);
    while let Some(candidate) = current {
        if candidate.is_dir() {
            return Some(candidate.to_path_buf());
        }
        current = candidate.parent();
    }
    None
}

fn check_executable_permissions(executable: &Path) -> Result<(), PermissionsFailure> {
    let metadata = fs::metadata(executable).map_err(|error| PermissionsFailure {
        path: executable.to_path_buf(),
        reason: error.to_string(),
        noexec: false,
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = metadata.permissions().mode();
        if mode & 0o111 == 0 {
            return Err(PermissionsFailure {
                path: executable.to_path_buf(),
                reason: format!("file mode {mode:o} does not have execute permission"),
                noexec: false,
            });
        }
    }

    #[cfg(not(unix))]
    let _ = metadata;

    #[cfg(target_os = "linux")]
    if is_path_on_noexec_mount(executable) {
        return Err(PermissionsFailure {
            path: executable.to_path_buf(),
            reason: "directory is mounted with the `noexec` option".to_owned(),
            noexec: true,
        });
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn is_path_on_noexec_mount(path: &Path) -> bool {
    let Ok(canonical) = dunce::canonicalize(path) else {
        return false;
    };
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    parse_proc_mounts_noexec(&mounts, &canonical)
}

/// Parses `/proc/mounts` content to determine whether the most-specific mount
/// covering `path` has the `noexec` mount option.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_mounts_noexec(mounts: &str, path: &Path) -> bool {
    let path_str = path.to_string_lossy();
    let mut best_len = 0usize;
    let mut best_noexec = false;
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        let Some(_device) = fields.next() else {
            continue;
        };
        let Some(mount_point) = fields.next() else {
            continue;
        };
        let Some(_fstype) = fields.next() else {
            continue;
        };
        let Some(options) = fields.next() else {
            continue;
        };
        let mount_point = mount_point.replace("\\040", " ");
        let matches = mount_point == "/"
            || path_str == mount_point
            || path_str
                .strip_prefix(&mount_point)
                .is_some_and(|rest| rest.starts_with('/'));
        if matches && mount_point.len() >= best_len {
            best_len = mount_point.len();
            best_noexec = options.split(',').any(|option| option == "noexec");
        }
    }
    best_noexec
}

/// Extracts missing shared library names from `ldd` output.
pub fn parse_ldd_missing(output: &str) -> Vec<String> {
    let mut missing = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some((lib, rest)) = trimmed.split_once("=>")
            && rest.trim().starts_with("not found")
        {
            let name = lib.trim().to_owned();
            if !name.is_empty() && !missing.contains(&name) {
                missing.push(name);
            }
        }
    }
    missing
}

fn classify_spawn_error(executable: &Path, error: io::Error) -> LaunchFailure {
    if error.kind() == io::ErrorKind::PermissionDenied {
        #[cfg(target_os = "linux")]
        let noexec = is_path_on_noexec_mount(executable);
        #[cfg(not(target_os = "linux"))]
        let noexec = false;
        let _ = executable;
        LaunchFailure::Permissions {
            reason: error.to_string(),
            noexec,
        }
    } else {
        LaunchFailure::Failed {
            exit_code: None,
            stderr: format!("could not spawn `{}`: {error}", executable.display()),
        }
    }
}

/// Classifies a non-zero or incomplete Chrome Headless Shell smoke-check into
/// an actionable [`LaunchFailure`].
pub fn classify_launch_failure(
    host: &HostSpec,
    exit_code: Option<i32>,
    stderr: &str,
    stdout: &str,
) -> LaunchFailure {
    let lower = stderr.to_ascii_lowercase();

    // 1. Missing shared libraries / dynamic linker failures.
    let missing_libs = extract_missing_libraries_from_stderr(stderr);
    if !missing_libs.is_empty() {
        return LaunchFailure::MissingSystemDependencies {
            missing: missing_libs,
            details: bounded_excerpt(stderr),
        };
    }
    // Windows STATUS_DLL_NOT_FOUND (0xC0000135 / -1073741515).
    if host.is_windows() && exit_code == Some(-1_073_741_515) {
        return LaunchFailure::MissingSystemDependencies {
            missing: vec!["required Windows runtime DLL (STATUS_DLL_NOT_FOUND)".to_owned()],
            details: bounded_excerpt(stderr),
        };
    }

    // 2. Chromium sandbox initialization failures (never silently bypass!).
    if looks_like_sandbox_failure(&lower) {
        let reason = if lower.contains("running as root without --no-sandbox") {
            "Chrome Headless Shell cannot initialize its sandbox when running as root".to_owned()
        } else if lower.contains("apparmor") || lower.contains("unprivileged_userns") {
            "unprivileged user namespaces are restricted by the Linux kernel or AppArmor".to_owned()
        } else if lower.contains("no usable sandbox")
            || lower.contains("suid sandbox")
            || lower.contains("failed to move to new namespace")
            || lower.contains("sandbox_host_linux")
        {
            "the Linux Chromium sandbox could not initialize (user namespaces or seccomp unavailable)"
                .to_owned()
        } else if lower.contains("seatbelt") || lower.contains("sandbox_init") {
            "macOS Seatbelt sandbox initialization failed".to_owned()
        } else {
            "Chromium's process sandbox failed to initialize on this host".to_owned()
        };
        return LaunchFailure::SandboxUnavailable {
            reason,
            details: bounded_excerpt(stderr),
        };
    }

    // 3. Execution permissions / quarantine / security policy blocks.
    if lower.contains("permission denied")
        || lower.contains("quarantine")
        || lower.contains("code signature invalid")
        || lower.contains("access is denied")
        || (host.is_macos() && lower.contains("killed: 9"))
    {
        return LaunchFailure::Permissions {
            reason: bounded_excerpt(stderr),
            noexec: lower.contains("noexec"),
        };
    }

    let detail = if !stderr.trim().is_empty() {
        bounded_excerpt(stderr)
    } else if !stdout.trim().is_empty() {
        format!(
            "smoke probe exited without expected DOM marker (stdout: {})",
            bounded_excerpt(stdout)
        )
    } else {
        "Chrome Headless Shell exited without producing smoke-check output".to_owned()
    };

    LaunchFailure::Failed {
        exit_code,
        stderr: detail,
    }
}

fn looks_like_sandbox_failure(lower_stderr: &str) -> bool {
    const PATTERNS: [&str; 13] = [
        "no usable sandbox",
        "suid sandbox",
        "running as root without --no-sandbox",
        "unprivileged_userns",
        "apparmor",
        "failed to move to new namespace",
        "sandbox_host_linux",
        "zygote_host_impl_linux",
        "fatal:sandbox",
        "sbox_fatal",
        "sandbox::resultcode",
        "seatbelt",
        "sandbox_init",
    ];
    PATTERNS
        .iter()
        .any(|pattern| lower_stderr.contains(pattern))
}

fn extract_missing_libraries_from_stderr(stderr: &str) -> Vec<String> {
    let mut missing = Vec::new();
    for line in stderr.lines() {
        // Linux glibc loader:
        // "chrome-headless-shell: error while loading shared libraries: libnss3.so: cannot open shared object file"
        if let Some((_, rest)) = line.split_once("error while loading shared libraries:")
            && let Some((lib, _)) = rest.split_once(':')
        {
            let name = lib.trim().to_owned();
            if !name.is_empty() && !missing.contains(&name) {
                missing.push(name);
            }
        }
        // macOS dyld:
        // "dyld: Library not loaded: @rpath/libfoo.dylib"
        if let Some((_, rest)) = line.split_once("Library not loaded:") {
            let name = rest.trim().to_owned();
            if !name.is_empty() && !missing.contains(&name) {
                missing.push(name);
            }
        }
    }
    missing
}

fn bounded_excerpt(text: &str) -> String {
    const MAX_CHARS: usize = 600;
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_CHARS {
        trimmed.to_owned()
    } else {
        let mut excerpt: String = trimmed.chars().take(MAX_CHARS).collect();
        excerpt.push_str("...");
        excerpt
    }
}

/// Runs the full diagnostic pipeline for `host`, `data_dir`, `pinned_version`,
/// and `installed_state` using `probe`.
pub(crate) async fn run_diagnostics(
    host: &HostSpec,
    data_dir: &Path,
    pinned_version: &str,
    platform: Result<BrowserPlatform, UnsupportedHost>,
    installed_state: Option<InstalledState>,
    probe: &dyn BrowserProbe,
    launch_timeout: Duration,
) -> DiagnosticReport {
    let mut checks = Vec::new();

    let resolved_platform = match platform {
        Ok(platform) => {
            checks.push(DiagnosticCheck {
                name: "host".to_owned(),
                status: CheckStatus::Pass,
                summary: format!("supported host {}/{} ({platform})", host.os, host.arch),
                details: None,
            });
            platform
        }
        Err(unsupported) => {
            checks.push(DiagnosticCheck {
                name: "host".to_owned(),
                status: CheckStatus::Fail,
                summary: unsupported.to_string(),
                details: None,
            });
            return DiagnosticReport {
                ready: false,
                host: HostReport {
                    os: host.os.clone(),
                    arch: host.arch.clone(),
                    platform: None,
                },
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: None,
                checks,
                problem: Some(DiagnosticProblem {
                    kind: DiagnosticKind::UnsupportedHost,
                    summary: unsupported.to_string(),
                    missing_dependencies: Vec::new(),
                    remedies: vec![
                        "Run Shaman's preview server on a supported host (Linux x86_64/aarch64, macOS aarch64/x86_64, or Windows x86_64/aarch64).".to_owned(),
                    ],
                    fallback_note: FALLBACK_NOTE.to_owned(),
                }),
            };
        }
    };

    let host_report = HostReport {
        os: host.os.clone(),
        arch: host.arch.clone(),
        platform: Some(resolved_platform),
    };

    let installed_browser = match installed_state {
        Some(InstalledState::Ready(browser)) => {
            checks.push(DiagnosticCheck {
                name: "installation".to_owned(),
                status: CheckStatus::Pass,
                summary: format!(
                    "verified Chrome Headless Shell {} ({})",
                    browser.version, browser.platform
                ),
                details: Some(format!("executable: {}", browser.executable_path.display())),
            });
            browser
        }
        Some(InstalledState::Corrupt {
            install_dir,
            reason,
        }) => {
            checks.push(DiagnosticCheck {
                name: "installation".to_owned(),
                status: CheckStatus::Fail,
                summary: format!("installation is corrupt: {reason}"),
                details: Some(format!("directory: {}", install_dir.display())),
            });
            return DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: None,
                checks,
                problem: Some(DiagnosticProblem {
                    kind: DiagnosticKind::CorruptInstallation,
                    summary: format!("managed preview browser installation is corrupt: {reason}"),
                    missing_dependencies: Vec::new(),
                    remedies: vec![
                        "Reinstall the managed preview browser with `shaman server preview-browser install --force`.".to_owned(),
                    ],
                    fallback_note: FALLBACK_NOTE.to_owned(),
                }),
            };
        }
        Some(InstalledState::NotInstalled) | None => {
            // Still check data directory permissions so an operator hears about unwritable paths early.
            if let Err(perm) = probe.check_permissions(data_dir, None).await {
                checks.push(DiagnosticCheck {
                    name: "permissions".to_owned(),
                    status: CheckStatus::Fail,
                    summary: format!("cannot access `{}`: {}", perm.path.display(), perm.reason),
                    details: None,
                });
                return DiagnosticReport {
                    ready: false,
                    host: host_report,
                    data_dir: data_dir.to_path_buf(),
                    pinned_version: pinned_version.to_owned(),
                    installed: None,
                    checks,
                    problem: Some(permissions_problem(&perm, host)),
                };
            }
            checks.push(DiagnosticCheck {
                name: "permissions".to_owned(),
                status: CheckStatus::Pass,
                summary: "data directory is accessible".to_owned(),
                details: None,
            });
            checks.push(DiagnosticCheck {
                name: "installation".to_owned(),
                status: CheckStatus::Fail,
                summary: format!("Chrome Headless Shell {pinned_version} is not installed"),
                details: None,
            });
            return DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: None,
                checks,
                problem: Some(DiagnosticProblem {
                    kind: DiagnosticKind::NotInstalled,
                    summary: format!(
                        "managed preview browser {pinned_version} is not installed under `{}`",
                        data_dir.display()
                    ),
                    missing_dependencies: Vec::new(),
                    remedies: vec![
                        "Install it with `shaman server preview-browser install`.".to_owned(),
                    ],
                    fallback_note: FALLBACK_NOTE.to_owned(),
                }),
            };
        }
    };

    let installed_info = InstalledBrowserInfo::from(&installed_browser);

    // Permissions check on data dir + executable.
    if let Err(perm) = probe
        .check_permissions(data_dir, Some(&installed_browser.executable_path))
        .await
    {
        checks.push(DiagnosticCheck {
            name: "permissions".to_owned(),
            status: CheckStatus::Fail,
            summary: format!(
                "permission error on `{}`: {}",
                perm.path.display(),
                perm.reason
            ),
            details: None,
        });
        return DiagnosticReport {
            ready: false,
            host: host_report,
            data_dir: data_dir.to_path_buf(),
            pinned_version: pinned_version.to_owned(),
            installed: Some(installed_info),
            checks,
            problem: Some(permissions_problem(&perm, host)),
        };
    }
    checks.push(DiagnosticCheck {
        name: "permissions".to_owned(),
        status: CheckStatus::Pass,
        summary: "data directory and browser executable permissions look good".to_owned(),
        details: None,
    });

    // System dependencies check (shared libraries).
    if let Err(missing) = probe
        .check_system_dependencies(&installed_browser.executable_path, host)
        .await
    {
        checks.push(DiagnosticCheck {
            name: "dependencies".to_owned(),
            status: CheckStatus::Fail,
            summary: format!("missing {} shared library(s)", missing.len()),
            details: Some(missing.join(", ")),
        });
        return DiagnosticReport {
            ready: false,
            host: host_report,
            data_dir: data_dir.to_path_buf(),
            pinned_version: pinned_version.to_owned(),
            installed: Some(installed_info),
            checks,
            problem: Some(missing_dependencies_problem(missing, host, None)),
        };
    }
    checks.push(DiagnosticCheck {
        name: "dependencies".to_owned(),
        status: CheckStatus::Pass,
        summary: "required system libraries are present".to_owned(),
        details: None,
    });

    // Sandboxed launch smoke-check (never disables sandboxing).
    match probe
        .smoke_check_sandboxed(&installed_browser.executable_path, host, launch_timeout)
        .await
    {
        Ok(success) => {
            checks.push(DiagnosticCheck {
                name: "sandbox".to_owned(),
                status: CheckStatus::Pass,
                summary: format!(
                    "sandboxed launch succeeded in {} ms",
                    success.elapsed.as_millis()
                ),
                details: None,
            });
            DiagnosticReport {
                ready: true,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: Some(installed_info),
                checks,
                problem: None,
            }
        }
        Err(LaunchFailure::Permissions { reason, noexec }) => {
            let perm = PermissionsFailure {
                path: installed_browser.executable_path.clone(),
                reason: reason.clone(),
                noexec,
            };
            checks.push(DiagnosticCheck {
                name: "sandbox".to_owned(),
                status: CheckStatus::Fail,
                summary: format!("could not execute browser: {reason}"),
                details: None,
            });
            DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: Some(installed_info),
                checks,
                problem: Some(permissions_problem(&perm, host)),
            }
        }
        Err(LaunchFailure::MissingSystemDependencies { missing, details }) => {
            checks.push(DiagnosticCheck {
                name: "sandbox".to_owned(),
                status: CheckStatus::Fail,
                summary: format!(
                    "browser failed to load shared libraries: {}",
                    missing.join(", ")
                ),
                details: (!details.is_empty()).then_some(details.clone()),
            });
            DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: Some(installed_info),
                checks,
                problem: Some(missing_dependencies_problem(missing, host, Some(&details))),
            }
        }
        Err(LaunchFailure::SandboxUnavailable { reason, details }) => {
            checks.push(DiagnosticCheck {
                name: "sandbox".to_owned(),
                status: CheckStatus::Fail,
                summary: reason.clone(),
                details: (!details.is_empty()).then_some(details),
            });
            DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: Some(installed_info),
                checks,
                problem: Some(sandbox_problem(&reason, host)),
            }
        }
        Err(LaunchFailure::TimedOut(timeout)) => {
            let summary = format!(
                "sandboxed preview browser launch timed out after {} seconds",
                timeout.as_secs()
            );
            checks.push(DiagnosticCheck {
                name: "sandbox".to_owned(),
                status: CheckStatus::Fail,
                summary: summary.clone(),
                details: None,
            });
            DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: Some(installed_info),
                checks,
                problem: Some(DiagnosticProblem {
                    kind: DiagnosticKind::LaunchTimedOut,
                    summary,
                    missing_dependencies: Vec::new(),
                    remedies: vec![
                        "Check host CPU/memory load and security tools inspecting new processes, then re-run `shaman server preview-browser diagnose`.".to_owned(),
                        "If the install appears damaged, run `shaman server preview-browser install --force`.".to_owned(),
                    ],
                    fallback_note: FALLBACK_NOTE.to_owned(),
                }),
            }
        }
        Err(LaunchFailure::Failed { exit_code, stderr }) => {
            let code_note = exit_code
                .map(|code| format!(" (exit code {code})"))
                .unwrap_or_default();
            let summary = format!("sandboxed preview browser launch failed{code_note}");
            checks.push(DiagnosticCheck {
                name: "sandbox".to_owned(),
                status: CheckStatus::Fail,
                summary: summary.clone(),
                details: (!stderr.is_empty()).then_some(stderr),
            });
            DiagnosticReport {
                ready: false,
                host: host_report,
                data_dir: data_dir.to_path_buf(),
                pinned_version: pinned_version.to_owned(),
                installed: Some(installed_info),
                checks,
                problem: Some(DiagnosticProblem {
                    kind: DiagnosticKind::LaunchFailed,
                    summary,
                    missing_dependencies: Vec::new(),
                    remedies: vec![
                        "Inspect the launch details above, ensure required OS libraries and sandbox support are enabled, and re-run `shaman server preview-browser diagnose`.".to_owned(),
                        "To replace the installed browser files, run `shaman server preview-browser install --force`.".to_owned(),
                    ],
                    fallback_note: FALLBACK_NOTE.to_owned(),
                }),
            }
        }
    }
}

fn permissions_problem(failure: &PermissionsFailure, host: &HostSpec) -> DiagnosticProblem {
    let mut remedies = Vec::new();
    if failure.noexec {
        remedies.push(
            "Point `SHAMAN_DATA_DIR` to a filesystem mounted without `noexec`, or remount the data directory with execute permission."
                .to_owned(),
        );
    } else if host.is_macos() {
        remedies.push(
            "Ensure your user owns Shaman's data directory and remove any quarantine attribute, or reinstall with `shaman server preview-browser install --force`."
                .to_owned(),
        );
    } else if host.is_windows() {
        remedies.push(
            "Ensure your user account has read/write/execute permissions on Shaman's data directory and check whether endpoint security or Windows Defender blocked `chrome-headless-shell.exe`."
                .to_owned(),
        );
    } else {
        remedies.push(
            "Ensure your user has read, write, and execute permissions on Shaman's data directory, or reinstall with `shaman server preview-browser install --force`."
                .to_owned(),
        );
    }
    DiagnosticProblem {
        kind: DiagnosticKind::PermissionsError,
        summary: format!(
            "permissions prevented using the managed preview browser at `{}`: {}",
            failure.path.display(),
            failure.reason
        ),
        missing_dependencies: Vec::new(),
        remedies,
        fallback_note: FALLBACK_NOTE.to_owned(),
    }
}

fn missing_dependencies_problem(
    missing: Vec<String>,
    host: &HostSpec,
    _details: Option<&str>,
) -> DiagnosticProblem {
    let mut remedies = Vec::new();
    if host.is_linux() {
        remedies.push(
            "Install Chromium's runtime shared libraries, then re-run `shaman server preview-browser diagnose`."
                .to_owned(),
        );
        remedies.push(
            "Debian/Ubuntu: `sudo apt-get update && sudo apt-get install -y libnss3 libnspr4 libatk1.0-0 libatk-bridge2.0-0 libcups2 libdrm2 libxkbcommon0 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1 libpango-1.0-0 libcairo2 libasound2t64` (use `libasound2` on older releases)."
                .to_owned(),
        );
        remedies.push(
            "Fedora/RHEL: `sudo dnf install -y nss nspr atk at-spi2-atk cups-libs libdrm libxkbcommon libXcomposite libXdamage libXfixes libXrandr mesa-libgbm pango cairo alsa-lib`."
                .to_owned(),
        );
    } else if host.is_windows() {
        remedies.push(
            "Ensure Windows runtime DLLs are intact and reinstall the preview browser with `shaman server preview-browser install --force`."
                .to_owned(),
        );
    } else {
        remedies.push(
            "Reinstall the preview browser with `shaman server preview-browser install --force`."
                .to_owned(),
        );
    }

    DiagnosticProblem {
        kind: DiagnosticKind::MissingSystemDependencies,
        summary: format!(
            "managed preview browser is missing required system dependencies: {}",
            missing.join(", ")
        ),
        missing_dependencies: missing,
        remedies,
        fallback_note: FALLBACK_NOTE.to_owned(),
    }
}

fn sandbox_problem(reason: &str, host: &HostSpec) -> DiagnosticProblem {
    let mut remedies = Vec::new();
    if host.is_linux() {
        remedies.push(
            "Run Shaman as a non-root user with unprivileged user namespaces enabled (Shaman never disables Chromium's sandbox)."
                .to_owned(),
        );
        remedies.push(
            "On Ubuntu 24.04+ with AppArmor userns restrictions, grant an AppArmor profile for Shaman's `chrome-headless-shell` or allow unprivileged user namespaces for this server."
                .to_owned(),
        );
        remedies.push(
            "In containers, ensure the container runtime allows user namespaces and Chromium's seccomp filter rather than disabling sandboxing."
                .to_owned(),
        );
    } else if host.is_windows() {
        remedies.push(
            "Run Shaman under a standard user session that allows Windows Job Objects and restricted tokens (Shaman never disables Chromium's sandbox)."
                .to_owned(),
        );
        remedies.push(
            "Check whether antivirus or endpoint protection software is blocking Chromium's sandboxed renderer process."
                .to_owned(),
        );
    } else {
        remedies.push(
            "Run Shaman in a user environment that permits macOS Seatbelt sandboxing (Shaman never disables Chromium's sandbox)."
                .to_owned(),
        );
    }

    DiagnosticProblem {
        kind: DiagnosticKind::SandboxUnavailable,
        summary: format!("Chromium sandbox failed to start: {reason}"),
        missing_dependencies: Vec::new(),
        remedies,
        fallback_note: FALLBACK_NOTE.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandboxed_smoke_args_never_include_sandbox_disabling_flags() {
        let profile = if cfg!(windows) {
            PathBuf::from(r"C:\temp\shaman-profile")
        } else {
            PathBuf::from("/tmp/shaman-profile")
        };
        let args = sandboxed_smoke_args(&profile);
        let rendered: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        for forbidden in FORBIDDEN_SANDBOX_FLAGS {
            assert!(
                !rendered
                    .iter()
                    .any(|arg| arg == forbidden || arg.starts_with(&format!("{forbidden}="))),
                "smoke args must never disable sandboxing: found {forbidden} in {rendered:?}"
            );
        }
        assert!(rendered.iter().any(|arg| arg == "--dump-dom"));
        assert!(rendered.iter().any(|arg| arg.contains(SMOKE_PROBE_MARKER)));
    }

    #[test]
    fn ldd_parser_extracts_missing_libraries_only() {
        let sample = "\
\tlinux-vdso.so.1 (0x00007fff)
\tlibnss3.so => not found
\tlibgbm.so.1 => not found
\tlibpthread.so.0 => /lib/x86_64-linux-gnu/libpthread.so.0 (0x00007f)
\tlibnss3.so => not found
";
        assert_eq!(
            parse_ldd_missing(sample),
            vec!["libnss3.so".to_owned(), "libgbm.so.1".to_owned()]
        );
    }

    #[test]
    fn proc_mounts_parser_detects_most_specific_noexec_mount() {
        let mounts = "\
/dev/sda1 / ext4 rw,relatime 0 0
tmpfs /var/data tmpfs rw,nosuid,nodev,noexec 0 0
/dev/sdb1 /var/data/exec-ok ext4 rw,relatime 0 0
";
        assert!(!parse_proc_mounts_noexec(
            mounts,
            Path::new("/home/user/.local/share/shaman/chrome-headless-shell")
        ));
        assert!(parse_proc_mounts_noexec(
            mounts,
            Path::new("/var/data/shaman/chrome-headless-shell")
        ));
        assert!(!parse_proc_mounts_noexec(
            mounts,
            Path::new("/var/data/exec-ok/shaman/chrome-headless-shell")
        ));
    }

    #[test]
    fn launch_failure_classifier_identifies_missing_libs_sandbox_and_permissions() {
        let linux = HostSpec::new("linux", "x86_64");
        let missing = classify_launch_failure(
            &linux,
            Some(127),
            "chrome-headless-shell: error while loading shared libraries: libnss3.so: cannot open shared object file: No such file or directory",
            "",
        );
        assert!(matches!(
            missing,
            LaunchFailure::MissingSystemDependencies { ref missing, .. } if missing == &["libnss3.so"]
        ));

        let root_sandbox = classify_launch_failure(
            &linux,
            Some(1),
            "ERROR:zygote_host_impl_linux.cc(100)] Running as root without --no-sandbox is not supported.",
            "",
        );
        assert!(matches!(
            root_sandbox,
            LaunchFailure::SandboxUnavailable { .. }
        ));

        let apparmor = classify_launch_failure(
            &linux,
            Some(1),
            "FATAL:sandbox_host_linux.cc] No usable sandbox! Update your kernel or AppArmor profile.",
            "",
        );
        assert!(matches!(apparmor, LaunchFailure::SandboxUnavailable { .. }));

        let windows = HostSpec::new("windows", "x86_64");
        let missing_dll = classify_launch_failure(&windows, Some(-1_073_741_515), "", "");
        assert!(matches!(
            missing_dll,
            LaunchFailure::MissingSystemDependencies { .. }
        ));

        let macos = HostSpec::new("macos", "aarch64");
        let quarantine =
            classify_launch_failure(&macos, Some(137), "Code Signature Invalid / quarantine", "");
        assert!(matches!(quarantine, LaunchFailure::Permissions { .. }));
    }
}
