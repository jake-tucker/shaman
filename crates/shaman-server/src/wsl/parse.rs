//! Cross-platform parsers for Windows `wsl.exe` output (`--list --verbose`,
//! `--list --running --quiet`, `--version`), `wslinfo --vm-id`, `WSLENV`
//! merging, and Linux arch/glibc/musl preflight checks (Spec #1034 Sections
//! 4, 6.2, 7; ADR-0103; ADR-0104).
//!
//! Compiled and tested on macOS, Linux, and Windows with zero `cfg(windows)`
//! gates.

use std::{fmt, str::FromStr};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::pairing::VmId;

/// Minimum supported glibc `(major, minor)` on `x86_64` Linux.
pub const MIN_GLIBC_X86_64: (u32, u32) = (2, 34);
/// Minimum supported glibc `(major, minor)` on `aarch64` Linux.
pub const MIN_GLIBC_AARCH64: (u32, u32) = (2, 39);

/// Distribution state reported by `wsl.exe --list --verbose` (always English
/// in `--verbose` mode).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum WslDistroRunState {
    Running,
    Stopped,
    Installing,
    Uninstalling,
    Converting,
    Exporting,
    Compacting,
    Other(String),
}

impl WslDistroRunState {
    fn parse(token: &str) -> Self {
        match token.trim() {
            "Running" => Self::Running,
            "Stopped" => Self::Stopped,
            "Installing" => Self::Installing,
            "Uninstalling" => Self::Uninstalling,
            "Converting" => Self::Converting,
            "Exporting" => Self::Exporting,
            "Compacting" => Self::Compacting,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Whether the distro is currently running.
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }
}

/// One installed WSL distribution row parsed from `wsl.exe --list --verbose`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslDistroInfo {
    pub name: String,
    pub state: WslDistroRunState,
    pub version: u32,
    pub is_default: bool,
}

impl WslDistroInfo {
    /// Whether this distribution is WSL2 (`version == 2`).
    pub fn is_wsl2(&self) -> bool {
        self.version == 2
    }
}

/// Parsed result of `wsl.exe --version`, distinguishing modern Store/MSI WSL
/// (required by ADR-0103 for `wslinfo --vm-id`) from legacy inbox Windows 10 WSL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WslHostVersion {
    /// Modern Store/MSI WSL (`wsl --version` succeeded with version metadata).
    Modern {
        wsl_version: Option<String>,
        raw: String,
    },
    /// Legacy inbox Windows 10 WSL (`wsl --version` failed or emitted usage text).
    LegacyInbox { detail: String },
}

/// Supported Linux CPU architectures for WSL2 binary delivery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxArch {
    X86_64,
    Aarch64,
}

impl LinuxArch {
    /// Human-readable architecture name used in error messages.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    /// Rust / release-manifest target triple for this architecture.
    pub const fn target_triple(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-unknown-linux-gnu",
            Self::Aarch64 => "aarch64-unknown-linux-gnu",
        }
    }

    /// Minimum supported glibc `(major, minor)` version for this architecture.
    pub const fn min_glibc(self) -> (u32, u32) {
        match self {
            Self::X86_64 => MIN_GLIBC_X86_64,
            Self::Aarch64 => MIN_GLIBC_AARCH64,
        }
    }

    /// Example supported Linux distributions for error guidance.
    pub const fn min_distros_hint(self) -> &'static str {
        match self {
            Self::X86_64 => "e.g. Ubuntu 22.04+, Debian 12+, Fedora 35+",
            Self::Aarch64 => "e.g. Ubuntu 24.04+, Debian 13+, Fedora 40+",
        }
    }
}

/// Verified architecture and glibc metadata for a WSL2 Linux distribution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LinuxPreflight {
    pub arch: LinuxArch,
    pub target_triple: &'static str,
    pub glibc_version: (u32, u32),
}

/// Why a WSL2 Linux distribution failed arch/libc preflight before binary download.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LinuxPreflightError {
    UnsupportedArch {
        arch: String,
    },
    UnsupportedMusl {
        arch: LinuxArch,
        detected_version: Option<String>,
        min_glibc: (u32, u32),
    },
    GlibcTooOld {
        arch: LinuxArch,
        detected: String,
        min_glibc: (u32, u32),
    },
    UnknownLibc {
        arch: LinuxArch,
        detected: Option<String>,
        min_glibc: (u32, u32),
    },
}

impl fmt::Display for LinuxPreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedArch { arch } => write!(
                f,
                "{arch} Linux is not supported. Shaman is built for x86_64 (glibc >= 2.34) and aarch64 (glibc >= 2.39) Linux."
            ),
            Self::UnsupportedMusl {
                arch,
                detected_version,
                min_glibc: (maj, min),
            } => {
                let hint = arch.min_distros_hint();
                let arch_name = arch.as_str();
                match detected_version {
                    Some(ver) => write!(
                        f,
                        "musl Linux (detected musl {ver}, e.g. Alpine) is not supported. Shaman requires glibc >= {maj}.{min} on {arch_name} ({hint})."
                    ),
                    None => write!(
                        f,
                        "musl Linux (e.g. Alpine) is not supported. Shaman requires glibc >= {maj}.{min} on {arch_name} ({hint})."
                    ),
                }
            }
            Self::GlibcTooOld {
                arch,
                detected,
                min_glibc: (maj, min),
            } => write!(
                f,
                "glibc {detected} on {} Linux is too old; Shaman requires glibc >= {maj}.{min} on {} ({}).",
                arch.as_str(),
                arch.as_str(),
                arch.min_distros_hint()
            ),
            Self::UnknownLibc {
                arch,
                detected,
                min_glibc: (maj, min),
            } => {
                let arch_name = arch.as_str();
                let hint = arch.min_distros_hint();
                match detected {
                    Some(line) => write!(
                        f,
                        "Unsupported Linux C library (detected: {line}). Shaman requires glibc >= {maj}.{min} on {arch_name} ({hint})."
                    ),
                    None => write!(
                        f,
                        "Could not detect the Linux glibc version (neither getconf GNU_LIBC_VERSION nor ldd --version reported glibc). Shaman requires glibc >= {maj}.{min} on {arch_name} ({hint})."
                    ),
                }
            }
        }
    }
}

impl std::error::Error for LinuxPreflightError {}

/// Decodes raw bytes captured from `wsl.exe` stdout or stderr, handling:
/// - UTF-16LE with BOM (`FF FE`)
/// - UTF-16BE with BOM (`FE FF`)
/// - BOM-less UTF-16LE (default `wsl.exe` output when `WSL_UTF8=1` is ignored
///   on legacy inbox WSL)
/// - UTF-8 with or without BOM (`EF BB BF`)
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16_le(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16_be(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).replace('\0', "");
    }
    if looks_like_utf16_le(bytes) {
        return decode_utf16_le(bytes);
    }
    String::from_utf8_lossy(bytes).replace('\0', "")
}

fn looks_like_utf16_le(bytes: &[u8]) -> bool {
    if bytes.len() < 2 || !bytes.len().is_multiple_of(2) {
        return false;
    }
    let (pairs, _) = bytes.as_chunks::<2>();
    let odd_nulls = pairs
        .iter()
        .filter(|pair| pair[0] != 0 && pair[1] == 0)
        .count();
    let even_nulls = pairs
        .iter()
        .filter(|pair| pair[0] == 0 && pair[1] != 0)
        .count();
    // ASCII / Latin text encoded as UTF-16LE has NUL high bytes on odd indices.
    odd_nulls > 0 && odd_nulls * 4 >= pairs.len() && even_nulls == 0
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_start_matches('\u{feff}')
        .replace('\0', "")
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_start_matches('\u{feff}')
        .replace('\0', "")
}

/// Returns true when decoded `wsl.exe` output indicates no WSL distributions
/// are installed (for which `wsl.exe --list --verbose` exits `-1`).
pub fn indicates_no_installed_distros(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("no installed distributions") || lower.contains("has no installed distributions")
}

/// Returns true when decoded `wsl.exe` output indicates no WSL distributions
/// are currently running.
pub fn indicates_no_running_distros(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("no running distributions")
        || lower.contains("there are no running distributions")
        || indicates_no_installed_distros(text)
}

/// Parses raw stdout from `wsl.exe --list --verbose` (UTF-8 or UTF-16LE).
pub fn parse_wsl_list_verbose(bytes: &[u8]) -> Result<Vec<WslDistroInfo>> {
    let text = decode_wsl_output(bytes);
    if text.trim().is_empty() || indicates_no_installed_distros(&text) {
        return Ok(Vec::new());
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return Ok(Vec::new());
    }

    let mut distros = Vec::new();
    for (idx, raw_line) in lines.iter().enumerate() {
        // Parse from the right so distribution names containing spaces are preserved:
        //   "* Ubuntu 24.04   Running   2"
        //   "  Debian         Stopped   2"
        let trimmed_end = raw_line.trim_end();
        let Some((before_version, version_str)) = split_last_whitespace_token(trimmed_end) else {
            if idx == 0 {
                continue;
            }
            bail!("unexpected wsl --list --verbose row: `{raw_line}`");
        };
        let Ok(version) = version_str.parse::<u32>() else {
            // Header row (`NAME   STATE   VERSION` or localized equivalent).
            if idx == 0 {
                continue;
            }
            bail!("invalid WSL version `{version_str}` in row `{raw_line}`");
        };
        let Some((before_state, state_str)) = split_last_whitespace_token(before_version) else {
            bail!("missing state column in wsl --list --verbose row `{raw_line}`");
        };
        let name_part = before_state.trim();
        let (is_default, name) = if let Some(rest) = name_part.strip_prefix('*') {
            (true, rest.trim())
        } else {
            (false, name_part)
        };
        if name.is_empty() {
            bail!("missing distribution name in wsl --list --verbose row `{raw_line}`");
        }
        distros.push(WslDistroInfo {
            name: name.to_owned(),
            state: WslDistroRunState::parse(state_str),
            version,
            is_default,
        });
    }
    Ok(distros)
}

fn split_last_whitespace_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    let split_at = trimmed
        .rfind(char::is_whitespace)
        .map(|idx| idx + trimmed[idx..].chars().next().map_or(1, char::len_utf8));
    match split_at {
        Some(pos) => Some((trimmed[..pos].trim_end(), &trimmed[pos..])),
        None => None,
    }
}

/// Parses raw stdout from `wsl.exe --list --running --quiet` (UTF-8 or UTF-16LE).
pub fn parse_wsl_running_quiet(bytes: &[u8]) -> Vec<String> {
    let text = decode_wsl_output(bytes);
    if text.trim().is_empty() || indicates_no_running_distros(&text) {
        return Vec::new();
    }
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parses raw output and exit success from `wsl.exe --version`.
///
/// Modern Store/MSI WSL exits 0 and prints key/value version lines such as
/// `WSL version: 2.3.26.0`. Legacy inbox Windows 10 WSL fails with an invalid
/// option / usage message.
pub fn parse_wsl_version(bytes: &[u8], exit_success: bool) -> WslHostVersion {
    let raw = decode_wsl_output(bytes).trim().to_owned();
    if !exit_success {
        let detail = if raw.is_empty() {
            "legacy inbox WSL does not support `wsl --version`; run `wsl --update` to upgrade to Store/MSI WSL".to_owned()
        } else {
            raw
        };
        return WslHostVersion::LegacyInbox { detail };
    }

    // Look for key: value version lines (keys may be localized, e.g.
    // `WSL version: 2.3.26.0`, `WSL-Version: 2.3.26.0`, `WSL バージョン: 2.3.26.0`).
    let mut first_version = None;
    let mut kv_version_lines = 0usize;
    for line in raw.lines() {
        let Some((_, value)) = line.split_once(':').or_else(|| line.split_once('：')) else {
            continue;
        };
        if let Some(version) = extract_version_token(value) {
            kv_version_lines += 1;
            if first_version.is_none() {
                first_version = Some(version);
            }
        }
    }

    if kv_version_lines == 0 {
        let detail = if raw.is_empty() {
            "unexpected empty output from `wsl --version`; run `wsl --update`".to_owned()
        } else {
            raw
        };
        return WslHostVersion::LegacyInbox { detail };
    }

    WslHostVersion::Modern {
        wsl_version: first_version,
        raw,
    }
}

fn extract_version_token(value: &str) -> Option<String> {
    value.split_whitespace().find_map(|token| {
        let cleaned = token.trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.');
        let mut parts = cleaned.split('.');
        let first = parts.next()?;
        let second = parts.next()?;
        if !first.is_empty()
            && first.chars().all(|ch| ch.is_ascii_digit())
            && !second.is_empty()
            && second.chars().take_while(|ch| ch.is_ascii_digit()).count() > 0
        {
            Some(cleaned.to_owned())
        } else {
            None
        }
    })
}

/// Parses raw stdout from `wslinfo --vm-id` (UTF-8 or UTF-16LE) into a [`VmId`].
pub fn parse_vm_id(bytes: &[u8]) -> Result<VmId> {
    let text = decode_wsl_output(bytes);
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| anyhow::anyhow!("wslinfo --vm-id produced empty output"))?;
    VmId::from_str(line).with_context(|| format!("invalid WSL2 VM id `{line}`"))
}

/// Validates a WSL2 distribution's CPU architecture and C library against
/// Shaman's supported Linux targets (`x86_64` glibc >= 2.34, `aarch64` glibc >=
/// 2.39, refusing musl/Alpine and unsupported architectures), matching
/// `scripts/install.sh` verbatim.
pub fn parse_linux_preflight(
    uname_m: &str,
    getconf_glibc: &str,
    ldd_version: &str,
) -> std::result::Result<LinuxPreflight, LinuxPreflightError> {
    let raw_arch = uname_m.trim();
    let arch = match raw_arch {
        "x86_64" | "amd64" => LinuxArch::X86_64,
        "aarch64" | "arm64" => LinuxArch::Aarch64,
        other => {
            return Err(LinuxPreflightError::UnsupportedArch {
                arch: other.to_owned(),
            });
        }
    };
    let min_glibc = arch.min_glibc();

    if ldd_version.to_ascii_lowercase().contains("musl") {
        let detected_version = ldd_version
            .lines()
            .find(|line| line.to_ascii_lowercase().contains("version"))
            .and_then(|line| {
                line.split_whitespace()
                    .find(|token| is_major_minor_prefix(token))
                    .map(str::to_owned)
            });
        return Err(LinuxPreflightError::UnsupportedMusl {
            arch,
            detected_version,
            min_glibc,
        });
    }

    let ldd_first = ldd_version
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty());

    let mut glibc_raw = extract_glibc_from_getconf(getconf_glibc);
    if glibc_raw.is_none()
        && let Some(first) = ldd_first
    {
        let lower = first.to_ascii_lowercase();
        if lower.contains("glibc") || lower.contains("gnu libc") {
            glibc_raw = extract_last_numeric_version(first);
        }
    }

    let Some(detected) = glibc_raw else {
        return Err(LinuxPreflightError::UnknownLibc {
            arch,
            detected: ldd_first.map(str::to_owned),
            min_glibc,
        });
    };

    let Some((major, minor)) = parse_major_minor(&detected) else {
        return Err(LinuxPreflightError::UnknownLibc {
            arch,
            detected: Some(detected),
            min_glibc,
        });
    };

    if (major, minor) < min_glibc {
        return Err(LinuxPreflightError::GlibcTooOld {
            arch,
            detected,
            min_glibc,
        });
    }

    Ok(LinuxPreflight {
        arch,
        target_triple: arch.target_triple(),
        glibc_version: (major, minor),
    })
}

fn extract_glibc_from_getconf(output: &str) -> Option<String> {
    for line in output.lines() {
        if !line.to_ascii_lowercase().contains("glibc") {
            continue;
        }
        for token in line.split_whitespace() {
            if let Some(ver) = numeric_version_prefix(token) {
                return Some(ver.to_owned());
            }
        }
    }
    None
}

fn extract_last_numeric_version(line: &str) -> Option<String> {
    line.split_whitespace()
        .filter_map(numeric_version_prefix)
        .next_back()
        .map(str::to_owned)
}

fn numeric_version_prefix(token: &str) -> Option<&str> {
    let prefix_len = token
        .bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
        .count();
    let candidate = &token[..prefix_len];
    let parts: Vec<&str> = candidate.split('.').collect();
    if (parts.len() == 2 || parts.len() == 3)
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        Some(candidate)
    } else {
        None
    }
}

fn is_major_minor_prefix(token: &str) -> bool {
    let mut parts = token.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(second) = parts.next() else {
        return false;
    };
    !first.is_empty()
        && first.bytes().all(|b| b.is_ascii_digit())
        && !second.is_empty()
        && second.bytes().take_while(|b| b.is_ascii_digit()).count() > 0
}

fn parse_major_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Appends `entry` (e.g. `"SHAMAN_CHANNEL/u"`) to an existing `WSLENV` string
/// if that variable name is not already present, preserving existing entries.
pub fn merge_wslenv(existing: Option<&str>, entry: &str) -> String {
    let target_name = entry.split('/').next().unwrap_or(entry);
    let mut items: Vec<&str> = existing
        .unwrap_or("")
        .split(':')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect();
    let already_present = items.iter().any(|item| {
        item.split('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(target_name))
    });
    if !already_present {
        items.push(entry);
    }
    items.join(":")
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn to_utf16_le(text: &str, with_bom: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if with_bom {
            out.extend_from_slice(&[0xFF, 0xFE]);
        }
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn parse_wsl_list_verbose_handles_utf8_and_utf16le_with_spaces_and_states() {
        let sample = "  NAME                   STATE           VERSION\r\n\
                      * Ubuntu-24.04           Running         2\r\n\
                        Debian                 Stopped         2\r\n\
                        Legacy Ubuntu 20.04    Stopped         1\r\n\
                        docker-desktop-data    Converting      2\r\n";

        let expected = vec![
            WslDistroInfo {
                name: "Ubuntu-24.04".to_owned(),
                state: WslDistroRunState::Running,
                version: 2,
                is_default: true,
            },
            WslDistroInfo {
                name: "Debian".to_owned(),
                state: WslDistroRunState::Stopped,
                version: 2,
                is_default: false,
            },
            WslDistroInfo {
                name: "Legacy Ubuntu 20.04".to_owned(),
                state: WslDistroRunState::Stopped,
                version: 1,
                is_default: false,
            },
            WslDistroInfo {
                name: "docker-desktop-data".to_owned(),
                state: WslDistroRunState::Converting,
                version: 2,
                is_default: false,
            },
        ];

        assert_eq!(parse_wsl_list_verbose(sample.as_bytes()).unwrap(), expected);
        assert_eq!(
            parse_wsl_list_verbose(&to_utf16_le(sample, false)).unwrap(),
            expected
        );
        assert_eq!(
            parse_wsl_list_verbose(&to_utf16_le(sample, true)).unwrap(),
            expected
        );
    }

    #[test]
    fn parse_wsl_list_verbose_returns_empty_for_no_installed_distros() {
        let no_distros = "Windows Subsystem for Linux has no installed distributions.\r\n\
                          Use 'wsl.exe --list --online' to list available distributions\r\n";
        assert!(
            parse_wsl_list_verbose(&to_utf16_le(no_distros, false))
                .unwrap()
                .is_empty()
        );
        assert!(parse_wsl_list_verbose(b"").unwrap().is_empty());
        assert!(
            parse_wsl_list_verbose(b"  NAME   STATE   VERSION\r\n")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parse_wsl_running_quiet_handles_utf8_utf16le_and_empty() {
        let sample = "Ubuntu-24.04\r\nDebian\r\n";
        assert_eq!(
            parse_wsl_running_quiet(sample.as_bytes()),
            vec!["Ubuntu-24.04", "Debian"]
        );
        assert_eq!(
            parse_wsl_running_quiet(&to_utf16_le(sample, false)),
            vec!["Ubuntu-24.04", "Debian"]
        );
        assert!(parse_wsl_running_quiet(b"").is_empty());
        assert!(
            parse_wsl_running_quiet(&to_utf16_le(
                "There are no running distributions.\r\n",
                false
            ))
            .is_empty()
        );
    }

    #[test]
    fn parse_wsl_version_distinguishes_store_msi_and_legacy_inbox() {
        let store_en = "WSL version: 2.3.26.0\r\n\
                        Kernel version: 5.15.167.4-1\r\n\
                        WSLg version: 1.0.65\r\n\
                        Windows version: 10.0.22631.4460\r\n";
        assert_eq!(
            parse_wsl_version(store_en.as_bytes(), true),
            WslHostVersion::Modern {
                wsl_version: Some("2.3.26.0".to_owned()),
                raw: store_en.trim().to_owned(),
            }
        );
        assert_eq!(
            parse_wsl_version(&to_utf16_le(store_en, false), true),
            WslHostVersion::Modern {
                wsl_version: Some("2.3.26.0".to_owned()),
                raw: store_en.trim().to_owned(),
            }
        );

        // Localized Store WSL output (German / Japanese).
        let store_ja = "WSL バージョン: 2.4.11.0\r\nカーネル バージョン: 5.15.167.4-1\r\n";
        assert_eq!(
            parse_wsl_version(store_ja.as_bytes(), true),
            WslHostVersion::Modern {
                wsl_version: Some("2.4.11.0".to_owned()),
                raw: store_ja.trim().to_owned(),
            }
        );

        // Legacy inbox WSL fails `--version` with UTF-16LE usage text.
        let legacy = "Invalid command line option: --version\r\nCopyright (c) Microsoft.\r\n";
        assert!(matches!(
            parse_wsl_version(&to_utf16_le(legacy, false), false),
            WslHostVersion::LegacyInbox { .. }
        ));
        // Even if exit code was somehow 0 with usage text (no version lines), treat as legacy.
        assert!(matches!(
            parse_wsl_version(legacy.as_bytes(), true),
            WslHostVersion::LegacyInbox { .. }
        ));
    }

    #[test]
    fn parse_vm_id_handles_utf8_utf16le_braces_and_rejects_invalid() {
        let id = Uuid::new_v4();
        let plain = format!("{id}\r\n");
        let braced = format!("{{{id}}}\n");

        assert_eq!(parse_vm_id(plain.as_bytes()).unwrap(), VmId(id));
        assert_eq!(parse_vm_id(&to_utf16_le(&plain, false)).unwrap(), VmId(id));
        assert_eq!(parse_vm_id(braced.as_bytes()).unwrap(), VmId(id));
        assert!(parse_vm_id(b"").is_err());
        assert!(parse_vm_id(b"not-a-uuid\n").is_err());
    }

    #[test]
    fn parse_linux_preflight_enforces_arch_musl_and_glibc_floors() {
        // Supported x86_64 glibc 2.34 (exact floor) and 2.39.
        assert_eq!(
            parse_linux_preflight("x86_64", "glibc 2.34\n", "ldd (Ubuntu GLIBC 2.34) 2.34\n")
                .unwrap(),
            LinuxPreflight {
                arch: LinuxArch::X86_64,
                target_triple: "x86_64-unknown-linux-gnu",
                glibc_version: (2, 34),
            }
        );
        // Fallback to ldd --version when getconf is unavailable.
        assert_eq!(
            parse_linux_preflight(
                "amd64",
                "",
                "ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39\nCopyright (C) 2024\n"
            )
            .unwrap(),
            LinuxPreflight {
                arch: LinuxArch::X86_64,
                target_triple: "x86_64-unknown-linux-gnu",
                glibc_version: (2, 39),
            }
        );
        // Supported aarch64 glibc 2.39 (exact floor).
        assert_eq!(
            parse_linux_preflight("aarch64", "glibc 2.39", "").unwrap(),
            LinuxPreflight {
                arch: LinuxArch::Aarch64,
                target_triple: "aarch64-unknown-linux-gnu",
                glibc_version: (2, 39),
            }
        );
        // Too old x86_64 (Ubuntu 20.04 glibc 2.31).
        let err = parse_linux_preflight("x86_64", "glibc 2.31", "").unwrap_err();
        assert_eq!(
            err,
            LinuxPreflightError::GlibcTooOld {
                arch: LinuxArch::X86_64,
                detected: "2.31".to_owned(),
                min_glibc: (2, 34),
            }
        );
        assert!(err.to_string().contains("2.31"));
        assert!(err.to_string().contains("2.34"));

        // Too old aarch64 (glibc 2.35 < 2.39).
        let err = parse_linux_preflight("arm64", "glibc 2.35", "").unwrap_err();
        assert_eq!(
            err,
            LinuxPreflightError::GlibcTooOld {
                arch: LinuxArch::Aarch64,
                detected: "2.35".to_owned(),
                min_glibc: (2, 39),
            }
        );

        // Alpine / musl refused with detected version.
        let musl_ldd = "musl libc (x86_64)\nVersion 1.2.5\nDynamic Program Loader\n";
        let err = parse_linux_preflight("x86_64", "", musl_ldd).unwrap_err();
        assert_eq!(
            err,
            LinuxPreflightError::UnsupportedMusl {
                arch: LinuxArch::X86_64,
                detected_version: Some("1.2.5".to_owned()),
                min_glibc: (2, 34),
            }
        );
        assert!(err.to_string().contains("musl 1.2.5"));

        // Unsupported architecture refused.
        let err = parse_linux_preflight("riscv64", "glibc 2.39", "").unwrap_err();
        assert_eq!(
            err,
            LinuxPreflightError::UnsupportedArch {
                arch: "riscv64".to_owned(),
            }
        );

        // Unrecognized C library refused.
        let err = parse_linux_preflight("x86_64", "", "uClibc 1.0").unwrap_err();
        assert_eq!(
            err,
            LinuxPreflightError::UnknownLibc {
                arch: LinuxArch::X86_64,
                detected: Some("uClibc 1.0".to_owned()),
                min_glibc: (2, 34),
            }
        );
    }

    #[test]
    fn merge_wslenv_preserves_existing_and_avoids_duplicates() {
        assert_eq!(merge_wslenv(None, "SHAMAN_CHANNEL/u"), "SHAMAN_CHANNEL/u");
        assert_eq!(
            merge_wslenv(Some("WT_SESSION:USERPROFILE/p"), "SHAMAN_CHANNEL/u"),
            "WT_SESSION:USERPROFILE/p:SHAMAN_CHANNEL/u"
        );
        assert_eq!(
            merge_wslenv(Some("SHAMAN_CHANNEL/u:WT_SESSION"), "SHAMAN_CHANNEL/u"),
            "SHAMAN_CHANNEL/u:WT_SESSION"
        );
    }
}
