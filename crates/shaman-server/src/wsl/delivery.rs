//! WSL2 Linux preflight, existing-install inspection, ADR-0098 Ed25519 +
//! SHA-256 verified binary acquisition, dev-channel binary staging, atomic
//! stdin delivery, and login `PATH` probing (Spec #1034 Sections 6.1, 6.2, 6.4).

use std::{collections::HashSet, path::PathBuf};

use shaman_managed_client::channel::Channel;
use shaman_pairing::PairingProtocol;
use shaman_release_manifest::Version;

use crate::{
    protocol::{
        update::{ExternalManager, ManualGuidance, ManualReason, UpdateEligibility},
        wsl::WslSetupRequest,
    },
    updater::{ReleaseSource, UpdaterAccess, fetch_bare_linux_release, guidance_for},
    wsl::{
        host::{WslCommand, WslHost, WslHostError},
        parse::{LinuxPreflight, decode_wsl_output, parse_linux_preflight},
    },
    wsl_helpers::{BUILD_INFO_COMMAND, BuildInfo},
};

/// Environment variable overriding the Linux binary for dev / non-release WSL2 setup.
pub const WSL_BINARY_ENV: &str = "SHAMAN_WSL_BINARY";

/// POSIX `sh` script probing architecture, glibc/musl, `$HOME`, and `$XDG_DATA_HOME`.
const PREFLIGHT_SCRIPT: &str = concat!(
    "printf 'ARCH=%s\\n' \"$(uname -m 2>/dev/null || true)\"\n",
    "printf 'GETCONF=%s\\n' \"$(getconf GNU_LIBC_VERSION 2>/dev/null || true)\"\n",
    "printf 'LDD=%s\\n' \"$(ldd --version 2>&1 | head -n 1 || true)\"\n",
    "printf 'HOME=%s\\n' \"${HOME:-}\"\n",
    "printf 'XDG_DATA_HOME=%s\\n' \"${XDG_DATA_HOME:-}\"\n",
);

/// POSIX `sh` script streaming binary bytes from stdin into a hidden sibling
/// temp file (with `EXIT`/`INT`/`TERM`/`HUP` cleanup trap), setting mode `0755`,
/// and atomically replacing `$1`. Requires only `sh`/`mkdir`/`cat`/`chmod`/`mv`.
pub(crate) const ATOMIC_DELIVER_SCRIPT: &str = concat!(
    "set -eu\n",
    "dest=\"$1\"\n",
    "dir=\"$(dirname \"$dest\")\"\n",
    "mkdir -p \"$dir\"\n",
    "tmp=\"$dir/.shaman.install.$$\"\n",
    "trap 'rm -f \"$tmp\"' EXIT INT TERM HUP\n",
    "cat > \"$tmp\"\n",
    "chmod 755 \"$tmp\"\n",
    "mv -f \"$tmp\" \"$dest\"\n",
    "trap - EXIT INT TERM HUP\n",
);

/// Verified Linux environment discovered during `Preflight`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DistroPreflightEnv {
    pub(crate) linux: LinuxPreflight,
    pub(crate) home: String,
    pub(crate) xdg_data_home: Option<String>,
}

impl DistroPreflightEnv {
    /// Official release install location (`$HOME/.local/bin/shaman`), reserved
    /// strictly for `Channel::RELEASE`.
    pub(crate) fn release_bin_path(&self) -> String {
        format!("{}/.local/bin/shaman", self.home.trim_end_matches('/'))
    }

    /// Channel-scoped install location for dev / non-release channels
    /// (`${XDG_DATA_HOME:-$HOME/.local/share}/shaman/<channel>/bin/shaman`).
    pub(crate) fn channel_bin_path(&self, channel: &str) -> String {
        let data_home = self
            .xdg_data_home
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| value.trim_end_matches('/').to_owned())
            .unwrap_or_else(|| format!("{}/.local/share", self.home.trim_end_matches('/')));
        format!("{data_home}/shaman/{channel}/bin/shaman")
    }
}

/// Result of resolving or installing the Linux `shaman` binary inside a distro.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedLinuxBinary {
    /// Absolute Linux executable path inside the distro.
    pub(crate) executable: String,
    /// Installed version if known (from `__build-info` or downloaded manifest).
    pub(crate) version: Option<String>,
    /// Whether an existing compatible install was reused without downloading.
    pub(crate) reused_existing: bool,
}

/// Failure during preflight or binary delivery, preserving optional ADR-0099
/// manual upgrade guidance when an externally managed or non-writable install
/// cannot be overwritten.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeliveryError {
    pub(crate) phase: &'static str,
    pub(crate) message: String,
    pub(crate) manual_guidance: Option<ManualGuidance>,
}

impl DeliveryError {
    pub(crate) fn preflight(message: impl Into<String>) -> Self {
        Self {
            phase: "preflight",
            message: message.into(),
            manual_guidance: None,
        }
    }

    pub(crate) fn install(message: impl Into<String>) -> Self {
        Self {
            phase: "installing_binary",
            message: message.into(),
            manual_guidance: None,
        }
    }

    pub(crate) fn manual(phase: &'static str, guidance: ManualGuidance) -> Self {
        Self {
            phase,
            message: guidance.message.clone(),
            manual_guidance: Some(guidance),
        }
    }
}

/// Classification of an existing `shaman` installation inside a WSL2 distro.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ExistingInstall {
    None,
    Compatible {
        path: String,
        info: BuildInfo,
    },
    IncompatibleWritable {
        path: String,
        info: Option<BuildInfo>,
    },
    IncompatibleRefused {
        path: String,
        guidance: ManualGuidance,
    },
}

/// Whether `info` is both WSL vsock-capable and mutually protocol-compatible
/// with `local` (Spec #1034 Section 6.2).
pub(crate) fn is_build_compatible(info: &BuildInfo, local: PairingProtocol) -> bool {
    info.wsl_vsock && info.protocol_version >= local.floor && local.version >= info.protocol_floor
}

/// Runs `Preflight` inside `distro`, verifying architecture, glibc floor
/// (`x86_64 >= 2.34`, `aarch64 >= 2.39`, refusing musl/Alpine), and reading
/// `$HOME` / `$XDG_DATA_HOME`.
pub(crate) async fn probe_distro_preflight(
    host: &dyn WslHost,
    distro: &str,
) -> Result<DistroPreflightEnv, DeliveryError> {
    let output = host
        .run_command(WslCommand::exec(distro, "sh", ["-c", PREFLIGHT_SCRIPT]))
        .await
        .map_err(|error| DeliveryError::preflight(error.to_string()))?;
    if !output.success() {
        let stderr = decode_wsl_output(&output.stderr);
        return Err(DeliveryError::preflight(format!(
            "Linux preflight inside `{distro}` failed: {}",
            stderr.trim()
        )));
    }
    let text = decode_wsl_output(&output.stdout);
    let mut arch = String::new();
    let mut getconf = String::new();
    let mut ldd = String::new();
    let mut home = String::new();
    let mut xdg_data_home = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("ARCH=") {
            arch = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("GETCONF=") {
            getconf = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("LDD=") {
            ldd = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("HOME=") {
            home = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("XDG_DATA_HOME=") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                xdg_data_home = Some(trimmed.to_owned());
            }
        }
    }
    let linux = parse_linux_preflight(&arch, &getconf, &ldd)
        .map_err(|error| DeliveryError::preflight(error.to_string()))?;
    if home.is_empty() || !home.starts_with('/') {
        return Err(DeliveryError::preflight(format!(
            "could not determine Linux $HOME inside `{distro}`"
        )));
    }
    Ok(DistroPreflightEnv {
        linux,
        home,
        xdg_data_home,
    })
}

/// Probes `executable __build-info` inside `distro`, returning `Ok(Some(info))`
/// when it runs and outputs valid JSON, `Ok(None)` when the command fails or
/// does not understand `__build-info`, or `Err` on host transport failure.
pub(crate) async fn probe_build_info(
    host: &dyn WslHost,
    distro: &str,
    executable: &str,
) -> Result<Option<BuildInfo>, WslHostError> {
    let output = host
        .run_command(WslCommand::exec(distro, executable, [BUILD_INFO_COMMAND]))
        .await?;
    if !output.success() {
        return Ok(None);
    }
    let text = decode_wsl_output(&output.stdout);
    Ok(serde_json::from_str::<BuildInfo>(text.trim()).ok())
}

/// Probes `$HOME/.local/bin/shaman` (plus the channel-scoped bin path on
/// non-release channels), then login shell `command -v shaman`, classifying
/// any found installation as compatible, writable-incompatible, or
/// externally-managed/non-writable refusal.
pub(crate) async fn probe_existing_install(
    host: &dyn WslHost,
    distro: &str,
    channel: &str,
    preflight: &DistroPreflightEnv,
    local_protocol: PairingProtocol,
    release_url: &str,
) -> Result<ExistingInstall, DeliveryError> {
    let mut candidates = Vec::new();
    if channel != Channel::RELEASE {
        candidates.push(preflight.channel_bin_path(channel));
    }
    candidates.push(preflight.release_bin_path());
    if let Ok(output) = host
        .run_command(WslCommand::exec(
            distro,
            "sh",
            ["-lc", "command -v shaman 2>/dev/null || true"],
        ))
        .await
        && output.success()
    {
        let found = decode_wsl_output(&output.stdout).trim().to_owned();
        if !found.is_empty() && found.starts_with('/') {
            candidates.push(found);
        }
    }

    let mut seen = HashSet::new();
    let mut first_incompatible: Option<ExistingInstall> = None;
    for candidate in candidates {
        if !seen.insert(candidate.clone()) {
            continue;
        }
        if !linux_path_is_executable(host, distro, &candidate).await? {
            continue;
        }
        match probe_build_info(host, distro, &candidate)
            .await
            .map_err(|error| DeliveryError::preflight(error.to_string()))?
        {
            Some(info) => {
                if is_build_compatible(&info, local_protocol) {
                    return Ok(ExistingInstall::Compatible {
                        path: candidate,
                        info,
                    });
                }
                let classified = match &info.update_eligibility {
                    UpdateEligibility::ExternallyManaged { .. }
                    | UpdateEligibility::NotWritable { .. } => {
                        let guidance = guidance_for(&info.update_eligibility, release_url)
                            .unwrap_or_else(|| not_writable_guidance(&candidate, release_url));
                        ExistingInstall::IncompatibleRefused {
                            path: candidate,
                            guidance,
                        }
                    }
                    UpdateEligibility::Eligible
                    | UpdateEligibility::DevBuild
                    | UpdateEligibility::NonLastingPath => {
                        if linux_parent_is_writable(host, distro, &candidate).await? {
                            ExistingInstall::IncompatibleWritable {
                                path: candidate,
                                info: Some(info),
                            }
                        } else {
                            ExistingInstall::IncompatibleRefused {
                                path: candidate.clone(),
                                guidance: not_writable_guidance(&candidate, release_url),
                            }
                        }
                    }
                };
                if first_incompatible.is_none() {
                    first_incompatible = Some(classified);
                }
            }
            None => {
                // Pre-WSL Shaman binary that does not implement `__build-info`.
                let classified = if let Some(manager) =
                    detect_external_linux_manager(&candidate, &preflight.home)
                {
                    let eligibility = UpdateEligibility::ExternallyManaged { manager };
                    let guidance = guidance_for(&eligibility, release_url)
                        .unwrap_or_else(|| not_writable_guidance(&candidate, release_url));
                    ExistingInstall::IncompatibleRefused {
                        path: candidate,
                        guidance,
                    }
                } else if linux_parent_is_writable(host, distro, &candidate).await? {
                    ExistingInstall::IncompatibleWritable {
                        path: candidate,
                        info: None,
                    }
                } else {
                    ExistingInstall::IncompatibleRefused {
                        path: candidate.clone(),
                        guidance: not_writable_guidance(&candidate, release_url),
                    }
                };
                if first_incompatible.is_none() {
                    first_incompatible = Some(classified);
                }
            }
        }
    }

    Ok(first_incompatible.unwrap_or(ExistingInstall::None))
}

/// Resolves or installs the Linux `shaman` binary inside `distro`, honoring
/// official-release Ed25519 + SHA-256 verification and dev-channel / non-release
/// channel isolation (`--binary`, `SHAMAN_WSL_BINARY`, `--install-release`,
/// `SHAMAN_TEST_UPDATE_CONFIG`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn ensure_linux_binary(
    host: &dyn WslHost,
    distro: &str,
    channel: &str,
    local_protocol: PairingProtocol,
    updater_access: &UpdaterAccess,
    request: &WslSetupRequest,
    env_wsl_binary: Option<&str>,
    preflight: &DistroPreflightEnv,
    mut on_progress: impl FnMut(Option<u64>, Option<u64>, Option<String>) + Send,
) -> Result<ResolvedLinuxBinary, DeliveryError> {
    let is_release_channel = channel == Channel::RELEASE;
    let official_source = updater_access.source_for(is_release_channel);
    let release_tag = format!("v{}", updater_access.running_version());
    let release_url = shaman_release_manifest::release_url(&release_tag);

    // 1. Explicit `--binary <path>` or `SHAMAN_WSL_BINARY` takes precedence.
    let explicit_binary = request
        .binary
        .as_deref()
        .or(env_wsl_binary)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(raw_path) = explicit_binary {
        return resolve_explicit_binary(
            host,
            distro,
            channel,
            local_protocol,
            preflight,
            raw_path,
            &mut on_progress,
        )
        .await;
    }

    // 2. Explicit `--install-release <tag|latest>` downloads and verifies that
    //    release directly (staging into the channel-scoped bin path on
    //    non-release channels, or `$HOME/.local/bin/shaman` on `release`).
    if let Some(requested_tag) = request
        .install_release
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let source = updater_access
            .configured_source()
            .cloned()
            .unwrap_or_else(ReleaseSource::official);
        let dest = if is_release_channel {
            preflight.release_bin_path()
        } else {
            preflight.channel_bin_path(channel)
        };
        return download_and_deliver_release(
            host,
            distro,
            &source,
            requested_tag,
            preflight.linux.target_triple,
            &dest,
            updater_access,
            &mut on_progress,
        )
        .await;
    }

    // 3. Probe existing installs (`$HOME/.local/bin/shaman`, channel bin, login PATH).
    let existing = probe_existing_install(
        host,
        distro,
        channel,
        preflight,
        local_protocol,
        &release_url,
    )
    .await?;
    if let ExistingInstall::Compatible { path, info } = existing {
        return Ok(ResolvedLinuxBinary {
            executable: path,
            version: Some(info.version),
            reused_existing: true,
        });
    }

    // 4. Official release build (or configured test source): upgrade writable
    //    incompatible installs in place (stopping any running server first),
    //    refuse externally managed / non-writable installs with ADR-0099
    //    guidance, or download Windows's exact `v<windows_version>` release.
    if let Some(source) = official_source {
        let upgrade_path = match existing {
            ExistingInstall::IncompatibleRefused { guidance, .. } => {
                return Err(DeliveryError::manual("preflight", guidance));
            }
            ExistingInstall::IncompatibleWritable { path, .. } => {
                // Stop any running server on the old binary only once we know
                // we have a verified release source to replace it with.
                let _ = host
                    .run_command(WslCommand::exec(distro, &path, ["server", "stop"]))
                    .await;
                Some(path)
            }
            ExistingInstall::None | ExistingInstall::Compatible { .. } => None,
        };
        let dest = if is_release_channel {
            upgrade_path.unwrap_or_else(|| preflight.release_bin_path())
        } else {
            preflight.channel_bin_path(channel)
        };
        return download_and_deliver_release(
            host,
            distro,
            source,
            &release_tag,
            preflight.linux.target_triple,
            &dest,
            updater_access,
            &mut on_progress,
        )
        .await;
    }

    // 5. Dev build (`SHAMAN_RELEASE_TRACK` unset) or non-release channel with no
    //    override and no compatible existing install: NEVER download from GitHub
    //    and never stop an existing server when no replacement source is configured.
    Err(DeliveryError::install(format!(
        "This is a development build (channel `{channel}`), so Shaman will not automatically \
         download a release from GitHub. Build Shaman inside WSL2 and pass `--binary <linux-path>` \
         (or set `{WSL_BINARY_ENV}`), pass a cross-compiled Linux ELF binary with `--binary <windows-path>`, \
         or explicitly install a release with `--install-release latest`."
    )))
}

/// Formats an ADR-0078-compliant incompatibility message naming the side to
/// update and never using the words "version" or "floor".
fn incompatible_binary_message(
    distro: &str,
    linux_path: &str,
    info: &BuildInfo,
    local: PairingProtocol,
) -> String {
    if !info.wsl_vsock {
        format!(
            "Shaman at `{linux_path}` inside `{distro}` does not support WSL2 connections; \
             update Shaman inside `{distro}`."
        )
    } else if info.protocol_version < local.floor {
        format!(
            "Shaman at `{linux_path}` inside `{distro}` is too old for this Windows server; \
             update Shaman inside `{distro}`."
        )
    } else if local.version < info.protocol_floor {
        format!(
            "Shaman at `{linux_path}` inside `{distro}` is too new for this Windows server; \
             update Shaman on Windows."
        )
    } else {
        format!(
            "Shaman at `{linux_path}` inside `{distro}` cannot speak with this Windows server; \
             update Shaman so both sides match."
        )
    }
}

async fn resolve_explicit_binary(
    host: &dyn WslHost,
    distro: &str,
    channel: &str,
    local_protocol: PairingProtocol,
    preflight: &DistroPreflightEnv,
    raw_path: &str,
    on_progress: &mut (impl FnMut(Option<u64>, Option<u64>, Option<String>) + Send),
) -> Result<ResolvedLinuxBinary, DeliveryError> {
    let linux_in_distro = classify_explicit_binary_path(host, distro, raw_path, &preflight.home)
        .await
        .map_err(|error| DeliveryError::install(error.to_string()))?;

    match linux_in_distro {
        ExplicitBinaryKind::LinuxInDistro(linux_path) => {
            if !linux_path_is_executable(host, distro, &linux_path).await? {
                return Err(DeliveryError::install(format!(
                    "Linux binary `{linux_path}` was not found or is not executable inside `{distro}`"
                )));
            }
            let version = match probe_build_info(host, distro, &linux_path)
                .await
                .map_err(|error| DeliveryError::install(error.to_string()))?
            {
                Some(info) => {
                    if !is_build_compatible(&info, local_protocol) {
                        return Err(DeliveryError::install(incompatible_binary_message(
                            distro,
                            &linux_path,
                            &info,
                            local_protocol,
                        )));
                    }
                    Some(info.version)
                }
                None => {
                    smoke_check_linux_binary(host, distro, &linux_path, None).await?;
                    None
                }
            };
            Ok(ResolvedLinuxBinary {
                executable: linux_path,
                version,
                reused_existing: false,
            })
        }
        ExplicitBinaryKind::HostFile(host_path) => {
            let bytes = tokio::fs::read(&host_path).await.map_err(|error| {
                DeliveryError::install(format!(
                    "could not read Linux binary `{}`: {error}",
                    host_path.display()
                ))
            })?;
            if bytes.is_empty() {
                return Err(DeliveryError::install(format!(
                    "Linux binary `{}` is empty",
                    host_path.display()
                )));
            }
            if bytes.starts_with(b"MZ") {
                return Err(DeliveryError::install(format!(
                    "`{}` appears to be a Windows executable (PE), not a Linux ELF binary",
                    host_path.display()
                )));
            }
            let dest = preflight.channel_bin_path(channel);
            let total = bytes.len() as u64;
            on_progress(
                Some(0),
                Some(total),
                Some(format!("staging binary into {dest}")),
            );
            deliver_binary_via_stdin(host, distro, &dest, bytes).await?;
            on_progress(
                Some(total),
                Some(total),
                Some("verifying binary".to_owned()),
            );
            smoke_check_linux_binary(host, distro, &dest, None).await?;
            let version = probe_build_info(host, distro, &dest)
                .await
                .ok()
                .flatten()
                .map(|info| info.version);
            Ok(ResolvedLinuxBinary {
                executable: dest,
                version,
                reused_existing: false,
            })
        }
    }
}

enum ExplicitBinaryKind {
    LinuxInDistro(String),
    HostFile(PathBuf),
}

async fn classify_explicit_binary_path(
    _host: &dyn WslHost,
    _distro: &str,
    raw: &str,
    home: &str,
) -> Result<ExplicitBinaryKind, WslHostError> {
    // Explicit Windows drive (`C:\...`, `C:/...`) or UNC (`\\...`) is always a host file.
    if looks_like_windows_path(raw) {
        return Ok(ExplicitBinaryKind::HostFile(PathBuf::from(raw)));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return Ok(ExplicitBinaryKind::LinuxInDistro(format!(
            "{}/{rest}",
            home.trim_end_matches('/')
        )));
    }
    if raw == "~" {
        return Ok(ExplicitBinaryKind::LinuxInDistro(home.to_owned()));
    }
    #[cfg(windows)]
    {
        if raw.starts_with('/') {
            return Ok(ExplicitBinaryKind::LinuxInDistro(raw.to_owned()));
        }
        Ok(ExplicitBinaryKind::HostFile(PathBuf::from(raw)))
    }
    #[cfg(not(windows))]
    {
        // On macOS/Linux (cross-platform test harness), distinguish a fake in-distro
        // Linux path from a temporary host ELF file by checking in-distro executability
        // first, then host file existence.
        if raw.starts_with('/') {
            let output = _host
                .run_command(WslCommand::exec(
                    _distro,
                    "sh",
                    ["-c", "test -x \"$1\"", "sh", raw],
                ))
                .await?;
            if output.success() {
                return Ok(ExplicitBinaryKind::LinuxInDistro(raw.to_owned()));
            }
            if std::path::Path::new(raw).is_file() {
                return Ok(ExplicitBinaryKind::HostFile(PathBuf::from(raw)));
            }
            return Ok(ExplicitBinaryKind::LinuxInDistro(raw.to_owned()));
        }
        Ok(ExplicitBinaryKind::HostFile(PathBuf::from(raw)))
    }
}

fn looks_like_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    path.starts_with("\\\\")
}

#[allow(clippy::too_many_arguments)]
async fn download_and_deliver_release(
    host: &dyn WslHost,
    distro: &str,
    source: &ReleaseSource,
    requested_tag: &str,
    target_triple: &str,
    dest: &str,
    updater_access: &UpdaterAccess,
    on_progress: &mut (impl FnMut(Option<u64>, Option<u64>, Option<String>) + Send),
) -> Result<ResolvedLinuxBinary, DeliveryError> {
    on_progress(
        Some(0),
        None,
        Some(format!("downloading Linux release {requested_tag}")),
    );
    let verified = fetch_bare_linux_release(
        source,
        requested_tag,
        target_triple,
        &updater_access.timings,
        |received, total| {
            on_progress(
                Some(received),
                Some(total),
                Some(format!("downloading Linux release {requested_tag}")),
            );
        },
    )
    .await
    .map_err(DeliveryError::install)?;

    let total = verified.binary_bytes.len() as u64;
    on_progress(
        Some(total),
        Some(total),
        Some(format!("installing into {dest}")),
    );
    deliver_binary_via_stdin(host, distro, dest, verified.binary_bytes).await?;
    smoke_check_linux_binary(host, distro, dest, Some(verified.version)).await?;

    Ok(ResolvedLinuxBinary {
        executable: dest.to_owned(),
        version: Some(verified.version.to_string()),
        reused_existing: false,
    })
}

/// Streams `binary_bytes` over `wsl.exe -d <distro> --cd / --exec sh -c '...'`
/// stdin into a hidden sibling temp file with an `EXIT` cleanup trap, sets mode
/// `0755`, and atomically renames into `dest`.
pub(crate) async fn deliver_binary_via_stdin(
    host: &dyn WslHost,
    distro: &str,
    dest: &str,
    binary_bytes: Vec<u8>,
) -> Result<(), DeliveryError> {
    let command = WslCommand::exec(distro, "sh", ["-c", ATOMIC_DELIVER_SCRIPT, "sh", dest])
        .with_stdin(binary_bytes);
    let output = host
        .run_command(command)
        .await
        .map_err(|error| DeliveryError::install(error.to_string()))?;
    if !output.success() {
        let stderr = decode_wsl_output(&output.stderr);
        return Err(DeliveryError::install(format!(
            "failed to install Linux binary to `{dest}` inside `{distro}`: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

/// Runs `<dest> --version` inside `distro` and verifies it exits cleanly
/// (and matches `shaman <expected>` when `expected` is provided).
pub(crate) async fn smoke_check_linux_binary(
    host: &dyn WslHost,
    distro: &str,
    dest: &str,
    expected: Option<Version>,
) -> Result<(), DeliveryError> {
    let output = host
        .run_command(WslCommand::exec(distro, dest, ["--version"]))
        .await
        .map_err(|error| DeliveryError::install(error.to_string()))?;
    if !output.success() {
        let stderr = decode_wsl_output(&output.stderr);
        return Err(DeliveryError::install(format!(
            "`{dest} --version` failed inside `{distro}`: {}",
            stderr.trim()
        )));
    }
    let said = decode_wsl_output(&output.stdout).trim().to_owned();
    if let Some(version) = expected {
        let want = format!("shaman {version}");
        if said != want {
            return Err(DeliveryError::install(format!(
                "installed `{dest}` reported `{said}` instead of `{want}`"
            )));
        }
    } else if !said.starts_with("shaman ") {
        return Err(DeliveryError::install(format!(
            "installed `{dest}` did not report a Shaman version (`{said}`)"
        )));
    }
    Ok(())
}

/// Checks whether the parent directory of `linux_executable` (typically
/// `$HOME/.local/bin`) is present on the distro's login shell `PATH` without
/// modifying any shell dotfiles.
pub(crate) async fn check_login_path(
    host: &dyn WslHost,
    distro: &str,
    linux_executable: &str,
    home: &str,
) -> bool {
    let Some(target_dir) = linux_parent_dir(linux_executable) else {
        return false;
    };
    let output = match host
        .run_command(WslCommand::exec(
            distro,
            "sh",
            ["-lc", "printf '%s' \"$PATH\""],
        ))
        .await
    {
        Ok(output) if output.success() => output,
        _ => return false,
    };
    let path_value = decode_wsl_output(&output.stdout);
    path_contains_dir(&path_value, target_dir, home)
}

/// Explicitly opts in (`--update-path`) to appending `target_dir` to
/// `$HOME/.profile` when missing from login `PATH`. Never called unless the
/// caller explicitly opted in.
pub(crate) async fn append_to_login_profile(
    host: &dyn WslHost,
    distro: &str,
    linux_executable: &str,
) -> Result<(), WslHostError> {
    let Some(target_dir) = linux_parent_dir(linux_executable) else {
        return Ok(());
    };
    const UPDATE_PROFILE_SCRIPT: &str = concat!(
        "set -eu\n",
        "dir=\"$1\"\n",
        "profile=\"${HOME}/.profile\"\n",
        "line=\"export PATH=\\\"${dir}:\\$PATH\\\"\"\n",
        "if [ ! -f \"$profile\" ] || ! grep -Fq \"$dir\" \"$profile\"; then\n",
        "  printf '\\n# Added by Shaman WSL setup\\n%s\\n' \"$line\" >> \"$profile\"\n",
        "fi\n",
    );
    let _ = host
        .run_command(WslCommand::exec(
            distro,
            "sh",
            ["-c", UPDATE_PROFILE_SCRIPT, "sh", target_dir],
        ))
        .await?;
    Ok(())
}

/// Formats the copyable command for a user to run Shaman inside `distro`.
pub(crate) fn format_wsl_command(
    distro: &str,
    linux_executable: &str,
    home: &str,
    on_login_path: bool,
) -> String {
    let basename = linux_executable
        .rsplit('/')
        .next()
        .unwrap_or(linux_executable);
    if on_login_path && basename == "shaman" {
        return format!("wsl -d {distro} -- shaman");
    }
    let home_prefix = format!("{}/", home.trim_end_matches('/'));
    if let Some(relative) = linux_executable.strip_prefix(&home_prefix) {
        return format!("wsl -d {distro} -- ~/{relative}");
    }
    format!("wsl -d {distro} -- {linux_executable}")
}

pub(crate) fn path_contains_dir(path_env: &str, target_dir: &str, home: &str) -> bool {
    let normalized_target = normalize_linux_dir(target_dir, home);
    path_env
        .split(':')
        .filter(|segment| !segment.is_empty())
        .any(|segment| normalize_linux_dir(segment, home) == normalized_target)
}

fn normalize_linux_dir(dir: &str, home: &str) -> String {
    let home_clean = home.trim_end_matches('/');
    let expanded = if dir == "~" {
        home_clean.to_owned()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        format!("{home_clean}/{rest}")
    } else if let Some(rest) = dir.strip_prefix("$HOME/") {
        format!("{home_clean}/{rest}")
    } else if dir == "$HOME" {
        home_clean.to_owned()
    } else {
        dir.to_owned()
    };
    let trimmed = expanded.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn linux_parent_dir(path: &str) -> Option<&str> {
    let (parent, _) = path.rsplit_once('/')?;
    if parent.is_empty() {
        Some("/")
    } else {
        Some(parent)
    }
}

async fn linux_path_is_executable(
    host: &dyn WslHost,
    distro: &str,
    path: &str,
) -> Result<bool, DeliveryError> {
    let output = host
        .run_command(WslCommand::exec(
            distro,
            "sh",
            ["-c", "test -x \"$1\"", "sh", path],
        ))
        .await
        .map_err(|error| DeliveryError::preflight(error.to_string()))?;
    Ok(output.success())
}

async fn linux_parent_is_writable(
    host: &dyn WslHost,
    distro: &str,
    path: &str,
) -> Result<bool, DeliveryError> {
    let output = host
        .run_command(WslCommand::exec(
            distro,
            "sh",
            ["-c", "test -w \"$(dirname \"$1\")\"", "sh", path],
        ))
        .await
        .map_err(|error| DeliveryError::preflight(error.to_string()))?;
    Ok(output.success())
}

fn detect_external_linux_manager(path: &str, home: &str) -> Option<ExternalManager> {
    let cargo_prefix = format!("{}/.cargo/bin/", home.trim_end_matches('/'));
    if path.starts_with(&cargo_prefix) {
        return Some(ExternalManager::Cargo);
    }
    if path.starts_with("/nix/store/") {
        return Some(ExternalManager::Nix);
    }
    if path.starts_with("/snap/") {
        return Some(ExternalManager::Snap);
    }
    if path.starts_with("/home/linuxbrew/") || path.contains("/Cellar/") {
        return Some(ExternalManager::Homebrew);
    }
    if path.starts_with("/usr/bin/")
        || path.starts_with("/bin/")
        || path.starts_with("/sbin/")
        || path.starts_with("/usr/sbin/")
    {
        return Some(ExternalManager::SystemPrefix);
    }
    None
}

fn not_writable_guidance(path: &str, release_url: &str) -> ManualGuidance {
    let dir = PathBuf::from(linux_parent_dir(path).unwrap_or("/"));
    guidance_for(
        &UpdateEligibility::NotWritable { directory: dir },
        release_url,
    )
    .unwrap_or_else(|| ManualGuidance {
        reason: ManualReason::NotWritable,
        message: format!("Cannot write to `{path}` without elevated permissions."),
        suggested_command: None,
        release_url: Some(release_url.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use axum::{
        Router, extract::Path as AxumPath, http::StatusCode, response::IntoResponse, routing::get,
    };
    use ring::digest;
    use shaman_pairing::VmId;
    use shaman_release_manifest::{
        ArchiveKind, Artifact, Artifacts, FileRef, MANIFEST_FILE, Manifest, PRODUCT,
        RELEASE_NOTES_FILE, RelativeFilename, ReleaseTrack, SIGNATURES_FILE, Sha256,
        SignatureEnvelope, SigningKey, TrustedKey, Version, sign_manifest, to_document,
    };

    use super::*;
    use crate::wsl::{
        host::{SpawnedWslAnchor, WslCommandOutput, WslHostStatus},
        parse::WslDistroInfo,
    };

    struct RecordedCommand {
        program: String,
        args: Vec<String>,
        stdin: Option<Vec<u8>>,
    }

    #[derive(Default)]
    struct MockWslState {
        files: HashMap<String, Vec<u8>>,
        build_infos: HashMap<String, BuildInfo>,
        versions: HashMap<String, String>,
        writable_dirs: HashSet<String>,
        login_path: String,
        command_v: Option<String>,
        arch: String,
        getconf: String,
        ldd: String,
        home: String,
        xdg_data_home: Option<String>,
        commands: Vec<RecordedCommand>,
        fail_deliver: bool,
    }

    struct MockDeliveryHost {
        state: Mutex<MockWslState>,
    }

    impl MockDeliveryHost {
        fn ubuntu_x64() -> Arc<Self> {
            let mut writable = HashSet::new();
            writable.insert("/home/alice/.local/bin".to_owned());
            writable.insert("/home/alice/.local/share/shaman/dev/bin".to_owned());
            Arc::new(Self {
                state: Mutex::new(MockWslState {
                    writable_dirs: writable,
                    login_path: "/usr/local/bin:/usr/bin:/bin".to_owned(),
                    arch: "x86_64".to_owned(),
                    getconf: "glibc 2.39".to_owned(),
                    ldd: "ldd (Ubuntu GLIBC 2.39-0ubuntu8) 2.39".to_owned(),
                    home: "/home/alice".to_owned(),
                    ..MockWslState::default()
                }),
            })
        }
    }

    #[async_trait::async_trait]
    impl WslHost for MockDeliveryHost {
        fn is_supported(&self) -> bool {
            true
        }

        async fn host_status(&self) -> WslHostStatus {
            WslHostStatus::Ready {
                wsl_version: Some("2.4.11.0".to_owned()),
            }
        }

        async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
            Ok(Vec::new())
        }

        async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
            Ok(Vec::new())
        }

        async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
            Ok(VmId(uuid::Uuid::from_bytes([1; 16])))
        }

        async fn run_command(&self, command: WslCommand) -> Result<WslCommandOutput, WslHostError> {
            let mut state = self.state.lock().unwrap();
            state.commands.push(RecordedCommand {
                program: command.program.clone(),
                args: command.args.clone(),
                stdin: command.stdin.clone(),
            });

            if command.program == "sh" && command.args.first().map(String::as_str) == Some("-c") {
                let script = command.args.get(1).map(String::as_str).unwrap_or("");
                if script == PREFLIGHT_SCRIPT {
                    let stdout = format!(
                        "ARCH={}\nGETCONF={}\nLDD={}\nHOME={}\nXDG_DATA_HOME={}\n",
                        state.arch,
                        state.getconf,
                        state.ldd,
                        state.home,
                        state.xdg_data_home.as_deref().unwrap_or("")
                    );
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: stdout.into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                if script == "test -x \"$1\"" {
                    let target = command.args.get(3).cloned().unwrap_or_default();
                    let exists = state.files.contains_key(&target)
                        || state.build_infos.contains_key(&target);
                    return Ok(WslCommandOutput {
                        exit_code: Some(if exists { 0 } else { 1 }),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                if script == "test -w \"$(dirname \"$1\")\"" {
                    let target = command.args.get(3).cloned().unwrap_or_default();
                    let dir = linux_parent_dir(&target).unwrap_or("/");
                    let writable = state.writable_dirs.contains(dir);
                    return Ok(WslCommandOutput {
                        exit_code: Some(if writable { 0 } else { 1 }),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                if script == ATOMIC_DELIVER_SCRIPT {
                    if state.fail_deliver {
                        return Ok(WslCommandOutput {
                            exit_code: Some(1),
                            stdout: Vec::new(),
                            stderr: b"disk full".to_vec(),
                        });
                    }
                    let dest = command.args.get(3).cloned().unwrap_or_default();
                    let bytes = command.stdin.unwrap_or_default();
                    // Simulate version reported by the delivered binary from its embedded payload.
                    let payload_str = String::from_utf8_lossy(&bytes);
                    if let Some(ver) = payload_str.strip_prefix("\x7fELF:shaman ") {
                        state
                            .versions
                            .insert(dest.clone(), format!("shaman {}", ver.trim()));
                    } else {
                        state
                            .versions
                            .insert(dest.clone(), "shaman 0.4.0".to_owned());
                    }
                    state.files.insert(dest, bytes);
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                if script.contains(".profile") {
                    let dir = command.args.get(3).cloned().unwrap_or_default();
                    state.login_path = format!("{dir}:{}", state.login_path);
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
            }

            if command.program == "sh" && command.args.first().map(String::as_str) == Some("-lc") {
                let script = command.args.get(1).map(String::as_str).unwrap_or("");
                if script.contains("command -v shaman") {
                    let stdout = state
                        .command_v
                        .as_deref()
                        .map(|path| format!("{path}\n"))
                        .unwrap_or_default();
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: stdout.into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                if script.contains("$PATH") {
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: state.login_path.as_bytes().to_vec(),
                        stderr: Vec::new(),
                    });
                }
            }

            if command.args.first().map(String::as_str) == Some(BUILD_INFO_COMMAND) {
                if let Some(info) = state.build_infos.get(&command.program) {
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: serde_json::to_vec(info).unwrap(),
                        stderr: Vec::new(),
                    });
                }
                return Ok(WslCommandOutput {
                    exit_code: Some(2),
                    stdout: Vec::new(),
                    stderr: b"error: unrecognized subcommand '__build-info'".to_vec(),
                });
            }

            if command.args.first().map(String::as_str) == Some("--version") {
                if let Some(ver) = state.versions.get(&command.program) {
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: format!("{ver}\n").into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                return Ok(WslCommandOutput {
                    exit_code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"not found".to_vec(),
                });
            }

            if command.args == ["server", "stop"] {
                return Ok(WslCommandOutput {
                    exit_code: Some(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }

            Ok(WslCommandOutput {
                exit_code: Some(1),
                stdout: Vec::new(),
                stderr: format!("unexpected command: {:?}", command.program).into_bytes(),
            })
        }

        async fn spawn_anchor(
            &self,
            _distro: &str,
            _linux_executable: &str,
            _channel: &str,
        ) -> Result<SpawnedWslAnchor, WslHostError> {
            Err(WslHostError::CommandFailed(
                "not used in delivery test".to_owned(),
            ))
        }
    }

    fn make_tar_gz(folder: &str, binary: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = flate2::write::GzEncoder::new(&mut out, flate2::Compression::none());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(binary.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, format!("{folder}/shaman"), binary)
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        out
    }

    struct MockReleaseServer {
        base_url: String,
        trusted_key: TrustedKey,
        _task: tokio::task::JoinHandle<()>,
    }

    async fn start_mock_release_server(
        tag: &str,
        version: Version,
        triple: &str,
        binary_bytes: &[u8],
        corrupt_archive: bool,
        corrupt_signature: bool,
    ) -> MockReleaseServer {
        let (signing_key, _) = SigningKey::generate().unwrap();
        let trusted_key = signing_key.trusted_key();

        let archive_name = format!("shaman-{tag}-{triple}.tar.gz");
        let archive_bytes = make_tar_gz(&format!("shaman-{tag}-{triple}"), binary_bytes);
        let sha = digest::digest(&digest::SHA256, &archive_bytes);
        let mut sha_arr = [0u8; 32];
        sha_arr.copy_from_slice(sha.as_ref());

        let mut bare = std::collections::BTreeMap::new();
        bare.insert(
            triple.to_owned(),
            Artifact {
                file: FileRef {
                    filename: RelativeFilename::new(&archive_name).unwrap(),
                    size: archive_bytes.len() as u64,
                    sha256: Sha256(sha_arr),
                },
                archive: ArchiveKind::TarGz,
            },
        );
        let manifest = Manifest {
            schema_version: shaman_release_manifest::SCHEMA_VERSION,
            product: PRODUCT.to_owned(),
            track: ReleaseTrack::Stable.to_string(),
            version,
            tag: tag.to_owned(),
            published_at: "2026-12-06T00:00:00Z".to_owned(),
            minimum_updater_version: Some(Version::new(0, 1, 0)),
            release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/{tag}"),
            release_notes: FileRef {
                filename: RelativeFilename::new(RELEASE_NOTES_FILE).unwrap(),
                sha256: Sha256([0u8; 32]),
                size: 2,
            },
            artifacts: Artifacts {
                bare,
                desktop: std::collections::BTreeMap::new(),
            },
        };
        let manifest_bytes = to_document(&manifest);
        let mut sig_bytes = sign_manifest(&manifest_bytes, &[signing_key]).unwrap();
        if corrupt_signature {
            let mut env: SignatureEnvelope = serde_json::from_slice(&sig_bytes).unwrap();
            env.signatures[0].ed25519 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==".to_owned();
            sig_bytes = to_document(&env);
        }

        let served_archive = if corrupt_archive {
            let mut tampered = archive_bytes.clone();
            if let Some(last) = tampered.last_mut() {
                *last ^= 0xAA;
            }
            tampered
        } else {
            archive_bytes
        };

        let mut files: HashMap<(String, String), Vec<u8>> = HashMap::new();
        files.insert((tag.to_owned(), MANIFEST_FILE.to_owned()), manifest_bytes);
        files.insert((tag.to_owned(), SIGNATURES_FILE.to_owned()), sig_bytes);
        files.insert((tag.to_owned(), archive_name), served_archive);
        let files = Arc::new(files);
        let latest_tag = tag.to_owned();

        let router = Router::new()
            .route(
                "/releases/latest",
                axum::routing::head({
                    let latest_tag = latest_tag.clone();
                    move || {
                        let location = format!("/releases/tag/{latest_tag}");
                        async move {
                            (
                                StatusCode::FOUND,
                                [(axum::http::header::LOCATION, location)],
                            )
                        }
                    }
                }),
            )
            .route(
                "/releases/download/{tag}/{filename}",
                get({
                    let files = files.clone();
                    move |AxumPath((t, f)): AxumPath<(String, String)>| {
                        let files = files.clone();
                        async move {
                            match files.get(&(t, f)) {
                                Some(body) => (StatusCode::OK, body.clone()).into_response(),
                                None => StatusCode::NOT_FOUND.into_response(),
                            }
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        MockReleaseServer {
            base_url: format!("http://{addr}"),
            trusted_key,
            _task: task,
        }
    }

    #[tokio::test]
    async fn official_release_verifies_ed25519_and_sha256_and_delivers_atomically_via_stdin() {
        let host = MockDeliveryHost::ubuntu_x64();
        let preflight = probe_distro_preflight(host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();
        assert_eq!(preflight.linux.target_triple, "x86_64-unknown-linux-gnu");

        let binary = b"\x7fELF:shaman 0.4.0\n";
        let server = start_mock_release_server(
            "v0.4.0",
            Version::new(0, 4, 0),
            "x86_64-unknown-linux-gnu",
            binary,
            false,
            false,
        )
        .await;
        let source = ReleaseSource::served_at(server.base_url, vec![server.trusted_key]);
        let access = UpdaterAccess::following(source).with_running_version(Version::new(0, 4, 0));

        let mut progress_updates = Vec::new();
        let resolved = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &access,
            &WslSetupRequest::default(),
            None,
            &preflight,
            |downloaded, total, _| progress_updates.push((downloaded, total)),
        )
        .await
        .unwrap();

        assert_eq!(resolved.executable, "/home/alice/.local/bin/shaman");
        assert_eq!(resolved.version.as_deref(), Some("0.4.0"));
        assert!(!resolved.reused_existing);
        assert!(!progress_updates.is_empty());

        let state = host.state.lock().unwrap();
        assert_eq!(
            state
                .files
                .get("/home/alice/.local/bin/shaman")
                .map(Vec::as_slice),
            Some(binary.as_slice())
        );
        // Verify atomic delivery script with EXIT trap was used via stdin.
        let deliver_cmd = state
            .commands
            .iter()
            .find(|cmd| {
                cmd.program == "sh"
                    && cmd.args.get(1).map(String::as_str) == Some(ATOMIC_DELIVER_SCRIPT)
            })
            .expect("atomic delivery script was invoked");
        assert!(deliver_cmd.args[1].contains("trap 'rm -f \"$tmp\"' EXIT INT TERM HUP"));
        assert_eq!(deliver_cmd.stdin.as_deref(), Some(binary.as_slice()));
        // Verify dotfiles were NOT silently edited.
        assert!(
            !state
                .commands
                .iter()
                .any(|cmd| { cmd.args.iter().any(|arg| arg.contains(".profile")) })
        );
    }

    #[tokio::test]
    async fn official_release_rejects_bad_ed25519_signature_and_bad_sha256() {
        let host = MockDeliveryHost::ubuntu_x64();
        let preflight = probe_distro_preflight(host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();

        // Tampered Ed25519 signature must be refused before any download.
        let bad_sig = start_mock_release_server(
            "v0.4.0",
            Version::new(0, 4, 0),
            "x86_64-unknown-linux-gnu",
            b"\x7fELF:shaman 0.4.0",
            false,
            true,
        )
        .await;
        let access = UpdaterAccess::following(ReleaseSource::served_at(
            bad_sig.base_url,
            vec![bad_sig.trusted_key],
        ))
        .with_running_version(Version::new(0, 4, 0));
        let err = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &access,
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("verification failed"), "{err:?}");

        // Tampered archive SHA-256 must be refused before staging into WSL.
        let bad_sha = start_mock_release_server(
            "v0.4.0",
            Version::new(0, 4, 0),
            "x86_64-unknown-linux-gnu",
            b"\x7fELF:shaman 0.4.0",
            true,
            false,
        )
        .await;
        let access = UpdaterAccess::following(ReleaseSource::served_at(
            bad_sha.base_url,
            vec![bad_sha.trusted_key],
        ))
        .with_running_version(Version::new(0, 4, 0));
        let err = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &access,
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(
            err.message.to_ascii_lowercase().contains("sha-256")
                || err.message.to_ascii_lowercase().contains("digest")
                || err.message.to_ascii_lowercase().contains("mismatch"),
            "{err:?}"
        );
        assert!(host.state.lock().unwrap().files.is_empty());
    }

    #[tokio::test]
    async fn existing_install_reuses_compatible_upgrades_writable_and_refuses_external() {
        // 1. Compatible existing install is reused without downloading.
        let host = MockDeliveryHost::ubuntu_x64();
        host.state.lock().unwrap().build_infos.insert(
            "/home/alice/.local/bin/shaman".to_owned(),
            BuildInfo {
                version: "0.4.1".to_owned(),
                protocol_version: crate::protocol::PROTOCOL_VERSION,
                protocol_floor: crate::protocol::PROTOCOL_FLOOR,
                build_identity: "abc".to_owned(),
                release_track: Some("stable".to_owned()),
                wsl_vsock: true,
                canonical_exe: PathBuf::from("/home/alice/.local/bin/shaman"),
                update_eligibility: UpdateEligibility::Eligible,
            },
        );
        let preflight = probe_distro_preflight(host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();
        let resolved = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &UpdaterAccess::dev_build(),
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert!(resolved.reused_existing);
        assert_eq!(resolved.executable, "/home/alice/.local/bin/shaman");

        // 2. Externally managed incompatible install on an official release is
        //    refused with ADR-0099 ManualGuidance.
        let ext_host = MockDeliveryHost::ubuntu_x64();
        {
            let mut st = ext_host.state.lock().unwrap();
            st.command_v = Some("/usr/bin/shaman".to_owned());
            st.build_infos.insert(
                "/usr/bin/shaman".to_owned(),
                BuildInfo {
                    version: "0.1.0".to_owned(),
                    protocol_version: 100,
                    protocol_floor: 100,
                    build_identity: "old".to_owned(),
                    release_track: Some("stable".to_owned()),
                    wsl_vsock: false,
                    canonical_exe: PathBuf::from("/usr/bin/shaman"),
                    update_eligibility: UpdateEligibility::ExternallyManaged {
                        manager: ExternalManager::SystemPrefix,
                    },
                },
            );
        }
        let preflight = probe_distro_preflight(ext_host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();
        let official_access =
            UpdaterAccess::following(ReleaseSource::served_at("http://127.0.0.1:9", Vec::new()))
                .with_running_version(Version::new(0, 4, 0));
        let err = ensure_linux_binary(
            ext_host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &official_access,
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.manual_guidance.as_ref().map(|g| g.reason),
            Some(ManualReason::ExternallyManaged)
        );

        // 3. Writable pre-WSL install stops existing server and upgrades in place.
        let upg_host = MockDeliveryHost::ubuntu_x64();
        upg_host.state.lock().unwrap().files.insert(
            "/home/alice/.local/bin/shaman".to_owned(),
            b"old-bin".to_vec(),
        );
        let server = start_mock_release_server(
            "v0.4.0",
            Version::new(0, 4, 0),
            "x86_64-unknown-linux-gnu",
            b"\x7fELF:shaman 0.4.0",
            false,
            false,
        )
        .await;
        let access = UpdaterAccess::following(ReleaseSource::served_at(
            server.base_url,
            vec![server.trusted_key],
        ))
        .with_running_version(Version::new(0, 4, 0));
        let preflight = probe_distro_preflight(upg_host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();
        let resolved = ensure_linux_binary(
            upg_host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &access,
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert!(!resolved.reused_existing);
        assert!(
            upg_host
                .state
                .lock()
                .unwrap()
                .commands
                .iter()
                .any(|c| c.program == "/home/alice/.local/bin/shaman"
                    && c.args == ["server", "stop"]),
            "writable pre-WSL upgrade must stop any running server first"
        );
    }

    #[tokio::test]
    async fn dev_build_never_downloads_silently_and_honors_binary_env_and_install_release() {
        let host = MockDeliveryHost::ubuntu_x64();
        let preflight = probe_distro_preflight(host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();

        // 1. Dev build with no override and no existing install fails with instructions (no network!).
        let err = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            "dev",
            PairingProtocol::CURRENT,
            &UpdaterAccess::dev_build(),
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("--binary"), "{err:?}");
        assert!(err.message.contains("SHAMAN_WSL_BINARY"), "{err:?}");

        // 2. Linux path via SHAMAN_WSL_BINARY runs in place without staging into ~/.local/bin.
        host.state.lock().unwrap().build_infos.insert(
            "/home/alice/src/shaman/target/debug/shaman".to_owned(),
            BuildInfo {
                version: "0.4.0-dev".to_owned(),
                protocol_version: crate::protocol::PROTOCOL_VERSION,
                protocol_floor: crate::protocol::PROTOCOL_FLOOR,
                build_identity: "dev".to_owned(),
                release_track: None,
                wsl_vsock: true,
                canonical_exe: PathBuf::from("/home/alice/src/shaman/target/debug/shaman"),
                update_eligibility: UpdateEligibility::DevBuild,
            },
        );
        let resolved = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            "dev",
            PairingProtocol::CURRENT,
            &UpdaterAccess::dev_build(),
            &WslSetupRequest::default(),
            Some("/home/alice/src/shaman/target/debug/shaman"),
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(
            resolved.executable,
            "/home/alice/src/shaman/target/debug/shaman"
        );

        // 3. Host/Windows ELF via --binary stages into channel-scoped bin path (never ~/.local/bin).
        let temp = tempfile::tempdir().unwrap();
        let elf_path = temp.path().join("shaman-linux");
        std::fs::write(&elf_path, b"\x7fELF:shaman 0.4.0").unwrap();
        let req = WslSetupRequest {
            binary: Some(elf_path.to_string_lossy().into_owned()),
            ..WslSetupRequest::default()
        };
        let resolved = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            "dev",
            PairingProtocol::CURRENT,
            &UpdaterAccess::dev_build(),
            &req,
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(
            resolved.executable,
            "/home/alice/.local/share/shaman/dev/bin/shaman"
        );
        assert!(
            !host
                .state
                .lock()
                .unwrap()
                .files
                .contains_key("/home/alice/.local/bin/shaman")
        );

        // 4. Explicit --install-release latest stages into channel-scoped bin path on non-release channel.
        let server = start_mock_release_server(
            "v0.5.0",
            Version::new(0, 5, 0),
            "x86_64-unknown-linux-gnu",
            b"\x7fELF:shaman 0.5.0",
            false,
            false,
        )
        .await;
        let access = UpdaterAccess::following(ReleaseSource::served_at(
            server.base_url,
            vec![server.trusted_key],
        ));
        let req = WslSetupRequest {
            install_release: Some("latest".to_owned()),
            ..WslSetupRequest::default()
        };
        let resolved = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            "dev",
            PairingProtocol::CURRENT,
            &access,
            &req,
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(
            resolved.executable,
            "/home/alice/.local/share/shaman/dev/bin/shaman"
        );
        assert_eq!(resolved.version.as_deref(), Some("0.5.0"));
    }

    #[tokio::test]
    async fn login_path_probing_does_not_edit_dotfiles_unless_opted_in() {
        let host = MockDeliveryHost::ubuntu_x64();
        let on_path = check_login_path(
            host.as_ref(),
            "Ubuntu-24.04",
            "/home/alice/.local/bin/shaman",
            "/home/alice",
        )
        .await;
        assert!(!on_path);
        assert_eq!(
            format_wsl_command(
                "Ubuntu-24.04",
                "/home/alice/.local/bin/shaman",
                "/home/alice",
                false
            ),
            "wsl -d Ubuntu-24.04 -- ~/.local/bin/shaman"
        );

        append_to_login_profile(
            host.as_ref(),
            "Ubuntu-24.04",
            "/home/alice/.local/bin/shaman",
        )
        .await
        .unwrap();
        let on_path_after = check_login_path(
            host.as_ref(),
            "Ubuntu-24.04",
            "/home/alice/.local/bin/shaman",
            "/home/alice",
        )
        .await;
        assert!(on_path_after);
        assert_eq!(
            format_wsl_command(
                "Ubuntu-24.04",
                "/home/alice/.local/bin/shaman",
                "/home/alice",
                true
            ),
            "wsl -d Ubuntu-24.04 -- shaman"
        );
    }

    #[tokio::test]
    async fn preflight_refuses_musl_and_old_glibc() {
        let host = MockDeliveryHost::ubuntu_x64();
        {
            let mut st = host.state.lock().unwrap();
            st.getconf = String::new();
            st.ldd = "musl libc (x86_64) Version 1.2.5".to_owned();
        }
        let err = probe_distro_preflight(host.as_ref(), "Alpine")
            .await
            .unwrap_err();
        assert!(err.message.contains("musl"), "{err:?}");

        {
            let mut st = host.state.lock().unwrap();
            st.getconf = "glibc 2.31".to_owned();
            st.ldd = "ldd (Ubuntu GLIBC 2.31-0ubuntu9) 2.31".to_owned();
        }
        let err = probe_distro_preflight(host.as_ref(), "Ubuntu-20.04")
            .await
            .unwrap_err();
        assert!(err.message.contains("2.34"), "{err:?}");
    }

    #[test]
    fn incompatible_binary_message_names_side_to_update_without_version_or_floor() {
        let local = PairingProtocol {
            version: 143,
            floor: 136,
        };
        let make_info = |wsl_vsock, protocol_version, protocol_floor| BuildInfo {
            version: "0.1.0".to_owned(),
            protocol_version,
            protocol_floor,
            build_identity: "id".to_owned(),
            release_track: None,
            wsl_vsock,
            canonical_exe: PathBuf::from("/home/alice/shaman"),
            update_eligibility: UpdateEligibility::DevBuild,
        };

        let no_vsock = incompatible_binary_message(
            "Ubuntu-24.04",
            "/home/alice/shaman",
            &make_info(false, 143, 136),
            local,
        );
        let linux_old = incompatible_binary_message(
            "Ubuntu-24.04",
            "/home/alice/shaman",
            &make_info(true, 130, 120),
            local,
        );
        let windows_old = incompatible_binary_message(
            "Ubuntu-24.04",
            "/home/alice/shaman",
            &make_info(true, 200, 150),
            local,
        );

        assert!(
            no_vsock.contains("update Shaman inside `Ubuntu-24.04`"),
            "{no_vsock}"
        );
        assert!(
            linux_old.contains("update Shaman inside `Ubuntu-24.04`"),
            "{linux_old}"
        );
        assert!(
            windows_old.contains("update Shaman on Windows"),
            "{windows_old}"
        );

        for msg in [&no_vsock, &linux_old, &windows_old] {
            let lower = msg.to_ascii_lowercase();
            assert!(
                !lower.contains("version"),
                "ADR-0078 forbids 'version': {msg}"
            );
            assert!(!lower.contains("floor"), "ADR-0078 forbids 'floor': {msg}");
        }
    }

    #[tokio::test]
    async fn dev_build_never_stops_incompatible_server_or_returns_manual_guidance() {
        // 1. Incompatible writable install on a dev build must NOT call `server stop`.
        let writable_host = MockDeliveryHost::ubuntu_x64();
        writable_host.state.lock().unwrap().files.insert(
            "/home/alice/.local/bin/shaman".to_owned(),
            b"old-bin".to_vec(),
        );
        let preflight = probe_distro_preflight(writable_host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();
        let err = ensure_linux_binary(
            writable_host.as_ref(),
            "Ubuntu-24.04",
            "dev",
            PairingProtocol::CURRENT,
            &UpdaterAccess::dev_build(),
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.manual_guidance.is_none(), "{err:?}");
        assert!(err.message.contains("--binary"), "{err:?}");
        assert!(err.message.contains("SHAMAN_WSL_BINARY"), "{err:?}");
        assert!(
            !writable_host
                .state
                .lock()
                .unwrap()
                .commands
                .iter()
                .any(|c| c.args == ["server", "stop"]),
            "dev build with no replacement source must not stop an existing Linux server"
        );

        // 2. Externally managed incompatible install on a dev build returns dev
        //    instructions rather than official-release ManualGuidance.
        let ext_host = MockDeliveryHost::ubuntu_x64();
        {
            let mut st = ext_host.state.lock().unwrap();
            st.command_v = Some("/usr/bin/shaman".to_owned());
            st.build_infos.insert(
                "/usr/bin/shaman".to_owned(),
                BuildInfo {
                    version: "0.1.0".to_owned(),
                    protocol_version: 100,
                    protocol_floor: 100,
                    build_identity: "old".to_owned(),
                    release_track: Some("stable".to_owned()),
                    wsl_vsock: false,
                    canonical_exe: PathBuf::from("/usr/bin/shaman"),
                    update_eligibility: UpdateEligibility::ExternallyManaged {
                        manager: ExternalManager::SystemPrefix,
                    },
                },
            );
        }
        let preflight = probe_distro_preflight(ext_host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();
        let err = ensure_linux_binary(
            ext_host.as_ref(),
            "Ubuntu-24.04",
            "dev",
            PairingProtocol::CURRENT,
            &UpdaterAccess::dev_build(),
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.manual_guidance.is_none(), "{err:?}");
        assert!(err.message.contains("--binary"), "{err:?}");
        assert!(err.message.contains("--install-release"), "{err:?}");
    }

    #[tokio::test]
    async fn official_release_targets_exact_windows_version_not_newer_latest() {
        let host = MockDeliveryHost::ubuntu_x64();
        let preflight = probe_distro_preflight(host.as_ref(), "Ubuntu-24.04")
            .await
            .unwrap();

        // Build a mock server hosting BOTH v0.4.0 and v0.5.0 with /releases/latest -> v0.5.0.
        let (signing_key, _) = SigningKey::generate().unwrap();
        let trusted_key = signing_key.trusted_key();
        let mut files: HashMap<(String, String), Vec<u8>> = HashMap::new();
        for (tag, version, binary) in [
            (
                "v0.4.0",
                Version::new(0, 4, 0),
                b"\x7fELF:shaman 0.4.0\n".as_slice(),
            ),
            (
                "v0.5.0",
                Version::new(0, 5, 0),
                b"\x7fELF:shaman 0.5.0\n".as_slice(),
            ),
        ] {
            let triple = "x86_64-unknown-linux-gnu";
            let archive_name = format!("shaman-{tag}-{triple}.tar.gz");
            let archive_bytes = make_tar_gz(&format!("shaman-{tag}-{triple}"), binary);
            let sha = digest::digest(&digest::SHA256, &archive_bytes);
            let mut sha_arr = [0u8; 32];
            sha_arr.copy_from_slice(sha.as_ref());
            let mut bare = std::collections::BTreeMap::new();
            bare.insert(
                triple.to_owned(),
                Artifact {
                    file: FileRef {
                        filename: RelativeFilename::new(&archive_name).unwrap(),
                        size: archive_bytes.len() as u64,
                        sha256: Sha256(sha_arr),
                    },
                    archive: ArchiveKind::TarGz,
                },
            );
            let manifest = Manifest {
                schema_version: shaman_release_manifest::SCHEMA_VERSION,
                product: PRODUCT.to_owned(),
                track: ReleaseTrack::Stable.to_string(),
                version,
                tag: tag.to_owned(),
                published_at: "2026-12-06T00:00:00Z".to_owned(),
                minimum_updater_version: Some(Version::new(0, 1, 0)),
                release_url: format!("https://github.com/jake-tucker/shaman/releases/tag/{tag}"),
                release_notes: FileRef {
                    filename: RelativeFilename::new(RELEASE_NOTES_FILE).unwrap(),
                    sha256: Sha256([0u8; 32]),
                    size: 2,
                },
                artifacts: Artifacts {
                    bare,
                    desktop: std::collections::BTreeMap::new(),
                },
            };
            let manifest_bytes = to_document(&manifest);
            let sig_bytes =
                sign_manifest(&manifest_bytes, std::slice::from_ref(&signing_key)).unwrap();
            files.insert((tag.to_owned(), MANIFEST_FILE.to_owned()), manifest_bytes);
            files.insert((tag.to_owned(), SIGNATURES_FILE.to_owned()), sig_bytes);
            files.insert((tag.to_owned(), archive_name), archive_bytes);
        }
        let files = Arc::new(files);
        let router = Router::new()
            .route(
                "/releases/latest",
                axum::routing::head(|| async {
                    (
                        StatusCode::FOUND,
                        [(axum::http::header::LOCATION, "/releases/tag/v0.5.0")],
                    )
                }),
            )
            .route(
                "/releases/download/{tag}/{filename}",
                get({
                    let files = files.clone();
                    move |AxumPath((t, f)): AxumPath<(String, String)>| {
                        let files = files.clone();
                        async move {
                            match files.get(&(t, f)) {
                                Some(body) => (StatusCode::OK, body.clone()).into_response(),
                                None => StatusCode::NOT_FOUND.into_response(),
                            }
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let access = UpdaterAccess::following(ReleaseSource::served_at(
            format!("http://{addr}"),
            vec![trusted_key],
        ))
        .with_running_version(Version::new(0, 4, 0));

        let resolved = ensure_linux_binary(
            host.as_ref(),
            "Ubuntu-24.04",
            Channel::RELEASE,
            PairingProtocol::CURRENT,
            &access,
            &WslSetupRequest::default(),
            None,
            &preflight,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(
            resolved.version.as_deref(),
            Some("0.4.0"),
            "official release setup must target Windows's exact v<windows_version> rather than newer latest"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn atomic_deliver_script_cleans_temp_file_when_killed_mid_stream() {
        use tokio::io::AsyncWriteExt as _;

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("bin").join("shaman");
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", ATOMIC_DELIVER_SCRIPT, "sh"])
            .arg(&dest)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"partial-bytes").await.unwrap();
        stdin.flush().await.unwrap();
        // Give sh a moment to create `.shaman.install.<pid>`, then send SIGTERM.
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        // A cancelled delivery loses its pipe as well, as when `wsl.exe` is killed. Close it before waiting: a shell
        // runs a trap only once its foreground `cat` returns, and `cat` returns only at the end of its input, so a
        // pipe still open here leaves both waiting for ever (macOS's `/bin/sh` does).
        drop(stdin);
        let _ = child.wait().await;
        assert!(
            !dest.exists(),
            "cancelled delivery must not create destination"
        );
        let bin_dir = dir.path().join("bin");
        if bin_dir.exists() {
            let leftovers: Vec<_> = std::fs::read_dir(&bin_dir)
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert!(
                leftovers.is_empty(),
                "EXIT/TERM trap must clean up sibling temp file, found: {leftovers:?}"
            );
        }
    }
}
