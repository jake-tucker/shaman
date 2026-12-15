//! Windows WSL2 discovery, bootstrap orchestration, identity-consent,
//! lifecycle, and coordinated update types for the local loopback
//! `Administration` API (Spec #1034 Sections 5, 6, 8; ADR-0096; ADR-0103;
//! ADR-0104).
//!
//! All types here are strictly loopback administration: refused to Peers,
//! never carried across a Pairing, and never offered to a Sidekick. None of
//! these types appear in `shaman-pairing-wire`.

use serde::{Deserialize, Serialize};

use crate::{
    identity::{IdentityKeyProblem, SoftwareFallbackTier},
    update::ManualGuidance,
};

/// The SSE event name on `GET /v1/events` carrying a live [`WslSnapshot`]
/// whenever WSL host/distro state, setup progress, pending identity consent,
/// or delegated update progress changes.
pub const WSL_STATUS_EVENT: &str = "wsl_status";

/// Query parameters for `GET /v1/wsl`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslStatusQuery {
    /// When `true`, re-runs non-waking host/distro discovery and checks
    /// `__build-info` on already-running paired distros to refresh update
    /// availability. Never wakes stopped distros.
    #[serde(default)]
    pub refresh: bool,
}

/// Host-level WSL availability on the local Server (Spec #1034 Section 8.3).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WslHostState {
    /// Non-Windows production host where WSL management is disabled.
    Unsupported,
    /// WSL is not installed on this Windows host (`wsl --install`).
    NotInstalled { detail: String },
    /// Legacy inbox Windows 10 WSL (`wsl --update` required for `wslinfo --vm-id`).
    LegacyInboxWsl { detail: String },
    /// Modern Store/MSI WSL is installed, but no distributions are installed
    /// yet (`wsl --install -d Ubuntu`).
    NoDistros {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wsl_version: Option<String>,
    },
    /// Modern Store/MSI WSL is ready with at least one distribution.
    Ready {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wsl_version: Option<String>,
    },
}

/// Why a configured paired WSL2 distribution is currently stopped (ADR-0104).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WslStoppedKind {
    /// Fresh Windows Server start; wakes lazily on first demand.
    Dormant,
    /// Stopped externally (`wsl --shutdown`, `wsl --terminate`, or VM exit).
    ExternallyStopped,
    /// Stopped by `shaman server stop` (`Manual stop`) inside WSL2.
    ManuallyStopped,
}

/// Why a configured WSL2 Remote is currently broken (Spec #1034 Section 8.3).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WslBrokenReason {
    /// The WSL distribution is no longer present in `wsl.exe --list --verbose`.
    DistroMissing,
    /// The recorded Linux executable inside the distro is missing (e.g. distro
    /// recreated under the same name).
    BinaryMissing { executable: String, detail: String },
    /// The distro's Server presented a different identity key than the paired
    /// fingerprint (attempt-scoped wrong pin / recreated distro; never marks
    /// the Pairing revoked).
    KeyMismatch { detail: String },
    /// The Pairing was revoked by the WSL2 Server.
    Revoked { detail: String },
}

/// Which Server a pending ADR-0096 identity-consent prompt applies to.
///
/// WSL2 distro consent and Windows host consent are strictly separate steps
/// and are never bundled (Spec #1034 Section 5).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WslIdentityConsentTarget {
    /// Consent applies strictly to the target WSL2 distro's Server identity key.
    WslDistro,
    /// Consent applies strictly to this Windows Server's own identity key.
    WindowsHost,
}

/// Which ADR-0096 pre-flight condition paused setup for explicit user consent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WslIdentityConsentKind {
    /// Standard hardware-unavailable fallback (`FallbackEligible`).
    FallbackEligible,
    /// Linux `/dev/tpmrm0` returned `EACCES`/`EPERM`: surfaces `tss` group
    /// remediation alongside guarded software fallback.
    LinuxTpmPermissionDenied,
    /// `allow_software: system` was already configured, no key exists yet, and
    /// the platform credential store did not answer: asks explicit consent to
    /// use `file` without silently downgrading.
    StoreRefusedFallback,
}

/// Guarded ADR-0096 identity-consent prompt emitted while a setup job is paused
/// in [`WslSetupPhase::AwaitingIdentityConsent`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslIdentityConsentPrompt {
    pub target: WslIdentityConsentTarget,
    pub kind: WslIdentityConsentKind,
    pub distro: String,
    /// The strongest software tier that can be consented to (`system` or `file`).
    pub tier: SoftwareFallbackTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_backend: Option<String>,
    pub cause: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Active phase of a per-distro serialized bootstrap job (Spec #1034 Section 8.2).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum WslSetupPhase {
    Preflight,
    InstallingBinary {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_downloaded: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    AwaitingIdentityConsent {
        prompt: WslIdentityConsentPrompt,
    },
    StartingServer,
    PairingToWsl,
    PairingBack,
}

/// Live state of one WSL distribution in [`WslSnapshot`] (Spec #1034 Section 8.3).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WslDistroState {
    ReadyToSetup,
    SettingUp {
        phase: WslSetupPhase,
    },
    PairedRunning,
    PairedStopped {
        reason: WslStoppedKind,
    },
    Updating {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Broken {
        reason: WslBrokenReason,
    },
    UnsupportedWsl1,
}

/// Post-setup handoff data produced after pairing commits (Spec #1034 Section 8.3).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslPostSetupHandoff {
    pub distro: String,
    pub remote_name: String,
    /// Whether `WSL2 -> Windows` pair-back completed.
    pub paired_back: bool,
    /// Error from `PairingBack` when `PairingToWsl` succeeded and pair-back
    /// failed (allowing independent retry without re-running full setup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_back_error: Option<String>,
    /// Resolved absolute Linux executable path persisted for `(distro, channel)`.
    pub linux_executable: String,
    /// Whether the installed binary's directory (typically `$HOME/.local/bin`)
    /// is on the distro's login shell `PATH`.
    pub on_login_path: bool,
    /// Copyable command to run Shaman inside WSL2 (`wsl -d <distro> -- shaman`
    /// or `wsl -d <distro> -- ~/.local/bin/shaman`).
    pub wsl_command: String,
    /// Count of enabled and available providers probed from the newly paired
    /// WSL2 Remote (`None` if the probe failed, falling back to onboarding
    /// guidance).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_available_providers: Option<u32>,
    /// Whether at least one enabled available provider was found on the WSL2 Remote.
    pub has_ready_provider: bool,
    /// Error detail when the post-setup provider probe failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_probe_error: Option<String>,
}

/// Terminal outcome of the most recent setup job for a distro.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WslSetupOutcome {
    Completed {
        handoff: WslPostSetupHandoff,
    },
    Failed {
        phase: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual_guidance: Option<ManualGuidance>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_problem: Option<IdentityKeyProblem>,
    },
    Cancelled,
}

/// Local update-availability metadata for a paired WSL2 distro (Spec #1034 Section 6.3).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslUpdateInfo {
    /// Whether this distro is known to be behind Windows or out-of-date.
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    /// Whether the paired Remote reported `RemoteStatus::Behind`.
    #[serde(default)]
    pub protocol_behind: bool,
    /// Manual upgrade guidance if the Linux install is externally managed or
    /// non-writable under ADR-0099.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_guidance: Option<ManualGuidance>,
}

/// Structured outcome of an explicit Windows-side delegated `shaman update --yes --json`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WslUpdateOutcome {
    Updated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_version: Option<String>,
    },
    UpToDate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    ManualOnly {
        guidance: ManualGuidance,
    },
    RolledBack {
        message: String,
    },
    Failed {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual_guidance: Option<ManualGuidance>,
    },
}

/// Snapshot row for one WSL distribution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslDistroSnapshot {
    pub name: String,
    pub wsl_version: u32,
    pub is_default: bool,
    pub state: WslDistroState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vsock_port: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux_executable: Option<String>,
    /// Whether reverse `WSL2 -> Windows` pair-back is known to have completed.
    #[serde(default)]
    pub paired_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<WslUpdateInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_setup: Option<WslSetupOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update: Option<WslUpdateOutcome>,
}

/// Live WSL host and per-distro state streamed to all concurrent local Clients.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslSnapshot {
    pub supported: bool,
    pub channel: String,
    pub windows_version: String,
    pub release_build: bool,
    pub host: WslHostState,
    pub distros: Vec<WslDistroSnapshot>,
}

impl WslSnapshot {
    /// Finds a distro row by name.
    pub fn distro(&self, name: &str) -> Option<&WslDistroSnapshot> {
        self.distros.iter().find(|entry| entry.name == name)
    }
}

const fn default_true() -> bool {
    true
}

/// Request to start (or attach to) a serialized WSL2 bootstrap job
/// (`POST /v1/wsl/setup`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslSetupRequest {
    /// Target WSL distribution name; when `None`, resolves WSL's default (`*`)
    /// distribution without waking stopped distros.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distro: Option<String>,
    /// Optional explicit Remote name on Windows (defaults to distro name,
    /// collision-suffixed if needed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    /// Whether to automatically pair back (`WSL2 -> Windows`). Defaults to `true`.
    #[serde(default = "default_true")]
    pub pair_back: bool,
    /// Optional explicit Remote name inside WSL2 for pair-back (defaults to `"windows"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_remote_name: Option<String>,
    /// Optional binary path override for dev builds / non-release channels (`--binary`).
    /// Linux paths run in place; Windows ELF paths are staged into the channel-scoped bin path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Optional explicit release tag or `"latest"` for dev builds / non-release channels
    /// (`--install-release <tag|latest>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_release: Option<String>,
    /// Optional non-interactive software identity allowance applied strictly to the
    /// target WSL2 distro (never to Windows's own Server identity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_wsl_software_identity: Option<SoftwareFallbackTier>,
    /// Explicit opt-in (`--update-path`) to append `$HOME/.local/bin` to the distro's
    /// login profile when missing from login `PATH`. Defaults to `false`.
    #[serde(default)]
    pub update_path: bool,
    /// When `true`, removes a broken pairing for this distro first before re-running
    /// setup (`Set up again` after `KeyMismatch` / `Revoked` / `BinaryMissing`).
    #[serde(default)]
    pub reset_broken_pairing: bool,
}

impl Default for WslSetupRequest {
    fn default() -> Self {
        Self {
            distro: None,
            remote_name: None,
            pair_back: true,
            windows_remote_name: None,
            binary: None,
            install_release: None,
            allow_wsl_software_identity: None,
            update_path: false,
            reset_broken_pairing: false,
        }
    }
}

/// Answer to `POST /v1/wsl/setup`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslSetupStartResponse {
    /// Resolved WSL distribution name (useful when `request.distro` was `None`).
    pub distro: String,
    /// `true` when this call attached to an already-running setup job for `distro`.
    pub attached: bool,
    pub snapshot: WslSnapshot,
}

/// User decision answering a pending [`WslIdentityConsentPrompt`]
/// (`POST /v1/wsl/distros/{distro}/setup/consent`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslIdentityConsentDecision {
    /// Must match the pending prompt's [`WslIdentityConsentPrompt::target`].
    pub target: WslIdentityConsentTarget,
    /// `Some(tier)` to approve software fallback with `tier`; `None` to cancel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_tier: Option<SoftwareFallbackTier>,
}

/// Request to complete or retry `WSL2 -> Windows` pair-back independently
/// (`POST /v1/wsl/distros/{distro}/pair-back`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslPairBackRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_remote_name: Option<String>,
}

/// Answer to `POST /v1/wsl/distros/{distro}/pair-back`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslPairBackResponse {
    pub distro: String,
    /// Remote name created/reused inside WSL2 (defaults to `"windows"`).
    pub windows_remote_name: String,
    pub snapshot: WslSnapshot,
}

/// Request to run an explicit Windows-delegated update inside a WSL2 distro
/// (`POST /v1/wsl/distros/{distro}/update`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslUpdateRequest {
    /// Caller confirmation flag (required by CLI when running or with active Sessions).
    #[serde(default)]
    pub yes: bool,
}

/// Answer to `POST /v1/wsl/distros/{distro}/update`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WslUpdateResponse {
    pub distro: String,
    pub outcome: WslUpdateOutcome,
    pub snapshot: WslSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_setup_request_defaults_pair_back_to_true() {
        let parsed: WslSetupRequest = serde_json::from_str("{}").unwrap();
        assert!(parsed.pair_back);
        assert!(!parsed.update_path);
        assert!(!parsed.reset_broken_pairing);
        assert_eq!(parsed, WslSetupRequest::default());
    }

    #[test]
    fn wsl_snapshot_roundtrips_all_states() {
        let snapshot = WslSnapshot {
            supported: true,
            channel: "release".to_owned(),
            windows_version: "0.4.0".to_owned(),
            release_build: true,
            host: WslHostState::Ready {
                wsl_version: Some("2.4.11.0".to_owned()),
            },
            distros: vec![WslDistroSnapshot {
                name: "Ubuntu-24.04".to_owned(),
                wsl_version: 2,
                is_default: true,
                state: WslDistroState::SettingUp {
                    phase: WslSetupPhase::AwaitingIdentityConsent {
                        prompt: WslIdentityConsentPrompt {
                            target: WslIdentityConsentTarget::WslDistro,
                            kind: WslIdentityConsentKind::FallbackEligible,
                            distro: "Ubuntu-24.04".to_owned(),
                            tier: SoftwareFallbackTier::File,
                            hardware_backend: Some("TPM 2.0".to_owned()),
                            cause: "no TPM is available here".to_owned(),
                            remediation: None,
                        },
                    },
                },
                remote_name: None,
                vsock_port: None,
                linux_executable: Some("/home/user/.local/bin/shaman".to_owned()),
                paired_back: false,
                update: None,
                last_setup: None,
                last_update: None,
            }],
        };
        let encoded = serde_json::to_string(&snapshot).unwrap();
        let decoded: WslSnapshot = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, snapshot);
    }
}
