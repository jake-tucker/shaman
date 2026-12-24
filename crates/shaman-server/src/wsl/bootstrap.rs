//! Windows Server WSL2 bootstrap orchestrator, pre-flight ADR-0096 identity
//! consent, pair-back coordination, post-setup provider/PATH handoff,
//! coordinated update detection, and explicit `update --yes --json` delegation
//! (Spec #1034 Sections 5, 6, 8; ADR-0096; ADR-0098/0099/0100; ADR-0008).

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex as StdMutex},
};

use serde::Deserialize;
use shaman_managed_client::channel::Channel;
use shaman_pairing::{PairingProtocol, validate_remote_name};
use shaman_release_manifest::Version;
use tokio::sync::{oneshot, watch};

use crate::{
    identity_admin::IdentityAdmin,
    protocol::{
        HardwareProbeOutcome, IdentityBacking, IdentityKeyProblem, IdentityProblemDisposition,
        IdentityStatus, IssueInviteRequest, ModelCatalog, ProviderCatalogStatus,
        RedeemInviteRequest, Remote, RemoteStatus, SessionError, SessionErrorCode, SettingMutation,
        SettingsSnapshot, SoftwareFallbackTier, Way,
        update::{ManualGuidance, ManualReason, UpdateEligibility},
        wsl::{
            WslBrokenReason, WslDistroSnapshot, WslDistroState, WslHostState,
            WslIdentityConsentDecision, WslIdentityConsentKind, WslIdentityConsentPrompt,
            WslIdentityConsentTarget, WslPairBackRequest, WslPairBackResponse, WslPostSetupHandoff,
            WslSetupOutcome, WslSetupPhase, WslSetupRequest, WslSetupStartResponse, WslSnapshot,
            WslStoppedKind, WslUpdateInfo, WslUpdateOutcome, WslUpdateRequest, WslUpdateResponse,
        },
    },
    server::operations::SessionOperations,
    serving::{IdentityKeyUnavailable, ServingController, WslPortScope},
    updater::{UpdaterAccess, guidance_for},
    wsl::{
        delivery::{
            DeliveryError, DistroPreflightEnv, WSL_BINARY_ENV, append_to_login_profile,
            check_login_path, ensure_linux_binary, format_wsl_command, probe_build_info,
            probe_distro_preflight,
        },
        host::{WslCommand, WslHost, WslHostStatus},
        parse::{WslDistroInfo, decode_wsl_output},
        records::WslDistroRecord,
        supervisor::{WakeDemand, WslSupervisor, WslWakeError, WslWakeState},
    },
    wsl_helpers::{
        DEFAULT_WINDOWS_REMOTE_NAME, WSL_ENABLE_SERVING_COMMAND, WSL_REDEEM_COMMAND,
        WslEnableServingInput, WslEnableServingOutput, WslRedeemInput,
    },
};

/// Error returned by [`WslService`] operations for HTTP status / `SessionError` mapping.
#[derive(Clone, Debug)]
pub struct WslServiceError {
    pub code: SessionErrorCode,
    pub message: String,
    pub identity_problem: Option<Box<IdentityKeyProblem>>,
}

impl WslServiceError {
    pub fn unsupported() -> Self {
        Self {
            code: SessionErrorCode::InvalidCommand,
            message: "WSL2 is only available on Windows".to_owned(),
            identity_problem: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::InvalidCommand,
            message: message.into(),
            identity_problem: None,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::RemoteNotFound,
            message: message.into(),
            identity_problem: None,
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::ServingListenerFailed,
            message: message.into(),
            identity_problem: None,
        }
    }

    pub fn identity(message: impl Into<String>, problem: IdentityKeyProblem) -> Self {
        Self {
            code: SessionErrorCode::IdentityKeyUnavailable,
            message: message.into(),
            identity_problem: Some(Box::new(problem)),
        }
    }

    pub fn into_session_error(self) -> SessionError {
        SessionError {
            identity_problem: self.identity_problem,
            ..SessionError::new(self.code, self.message)
        }
    }
}

/// Classification of an ADR-0096 pre-flight [`IdentityStatus`] check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum IdentityPreflightAction {
    Proceed,
    NeedsConsent(WslIdentityConsentPrompt),
    Fail {
        message: String,
        problem: IdentityKeyProblem,
    },
}

/// Classifies an ADR-0096 [`IdentityStatus`] into proceed, guarded consent, or
/// non-destructive failure (Spec #1034 Section 5).
pub(crate) fn classify_identity_status(
    status: &IdentityStatus,
    standing_problem: Option<&IdentityKeyProblem>,
    target: WslIdentityConsentTarget,
    distro: &str,
) -> IdentityPreflightAction {
    if let Some(problem) = standing_problem
        && matches!(
            problem.disposition,
            IdentityProblemDisposition::ConfirmedPermanentLoss
                | IdentityProblemDisposition::RemediationOnly
                | IdentityProblemDisposition::FixableUnlock
        )
    {
        return IdentityPreflightAction::Fail {
            message: problem.cause.clone(),
            problem: problem.clone(),
        };
    }

    // Debug/Cargo builds keep keys quietly in `file` with zero prompts.
    if !status.release_build {
        return IdentityPreflightAction::Proceed;
    }
    // Already keyed in hardware or software: no consent needed.
    if !matches!(status.backing, IdentityBacking::None) {
        return IdentityPreflightAction::Proceed;
    }
    // Explicit environment store override configured.
    if status.shaman_identity_store_override.is_some() {
        return IdentityPreflightAction::Proceed;
    }
    // Hardware TPM / enclave is ready.
    if status
        .hardware_probe
        .as_ref()
        .is_some_and(|probe| probe.outcome == HardwareProbeOutcome::Available)
    {
        return IdentityPreflightAction::Proceed;
    }

    let hardware_backend = status
        .hardware_probe
        .as_ref()
        .map(|probe| probe.backend.clone());
    let probe_cause = status
        .hardware_probe
        .as_ref()
        .and_then(|probe| probe.cause.clone());
    let probe_remediation = status
        .hardware_probe
        .as_ref()
        .and_then(|probe| probe.remediation.clone());

    // Already opted in to software fallback?
    match status.allow_software {
        Some(SoftwareFallbackTier::File) => return IdentityPreflightAction::Proceed,
        Some(SoftwareFallbackTier::System) => {
            // `store_refused_fallback`: `allow_software: system` is set, no key
            // exists yet, and Secret Service / platform store did not answer so
            // `strongest_software_tier` dropped to `File`. Never silently downgrade.
            if status.strongest_software_tier == Some(SoftwareFallbackTier::File) {
                return IdentityPreflightAction::NeedsConsent(WslIdentityConsentPrompt {
                    target,
                    kind: WslIdentityConsentKind::StoreRefusedFallback,
                    distro: distro.to_owned(),
                    tier: SoftwareFallbackTier::File,
                    hardware_backend,
                    cause: "the platform credential store did not answer, and Shaman will not \
                            fall back to an owner-only file without your consent"
                        .to_owned(),
                    remediation: Some(
                        "Unlock or start the platform credential store, or explicitly allow \
                         keeping the key in an owner-only file."
                            .to_owned(),
                    ),
                });
            }
            return IdentityPreflightAction::Proceed;
        }
        Some(SoftwareFallbackTier::Unknown) | None => {}
    }

    // No software opt-in yet; check hardware probe + strongest software tier.
    if let Some(tier) = status.strongest_software_tier {
        let is_tpm_permission_denied = status
            .hardware_probe
            .as_ref()
            .is_some_and(|probe| probe.outcome == HardwareProbeOutcome::FixableBlock);
        let kind = if is_tpm_permission_denied {
            WslIdentityConsentKind::LinuxTpmPermissionDenied
        } else {
            WslIdentityConsentKind::FallbackEligible
        };
        let cause = probe_cause.unwrap_or_else(|| match target {
            WslIdentityConsentTarget::WslDistro => {
                "WSL2 does not expose a TPM to Linux distributions".to_owned()
            }
            WslIdentityConsentTarget::WindowsHost => {
                "no hardware TPM is available on this Windows server".to_owned()
            }
        });
        return IdentityPreflightAction::NeedsConsent(WslIdentityConsentPrompt {
            target,
            kind,
            distro: distro.to_owned(),
            tier,
            hardware_backend,
            cause,
            remediation: probe_remediation,
        });
    }

    // Hardware failed with a non-fallback-eligible FixableBlock / Transient error.
    let cause = probe_cause.unwrap_or_else(|| {
        "the hardware identity store could not be reached for a new key".to_owned()
    });
    let remediation = probe_remediation.unwrap_or_default();
    IdentityPreflightAction::Fail {
        message: cause.clone(),
        problem: IdentityKeyProblem {
            disposition: IdentityProblemDisposition::RemediationOnly,
            hardware_backend,
            cause,
            remediation,
            blast_radius: Some(status.blast_radius),
        },
    }
}

/// Counts enabled, usable providers on a paired Remote's `ModelCatalog`.
pub(crate) fn count_enabled_available_providers(catalog: &ModelCatalog) -> u32 {
    catalog
        .providers
        .iter()
        .filter(|provider| match &provider.status {
            ProviderCatalogStatus::Fresh | ProviderCatalogStatus::Warning { .. } => true,
            ProviderCatalogStatus::Stale { .. } | ProviderCatalogStatus::Refreshing => {
                !provider.models.is_empty()
            }
            ProviderCatalogStatus::Disabled
            | ProviderCatalogStatus::Unavailable { .. }
            | ProviderCatalogStatus::Failed { .. }
            | ProviderCatalogStatus::Unknown => false,
        })
        .count() as u32
}

/// Chooses a valid, collision-free Remote name on Windows for `distro`.
pub(crate) fn choose_windows_remote_name(
    distro: &str,
    explicit: Option<&str>,
    existing_remotes: &HashSet<String>,
) -> Result<String, WslServiceError> {
    if let Some(name) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        validate_remote_name(name).map_err(|failure| WslServiceError::invalid(failure.message))?;
        if existing_remotes.contains(name) {
            return Err(WslServiceError::conflict(format!(
                "a remote named `{name}` already exists"
            )));
        }
        return Ok(name.to_owned());
    }

    // Default to distro name as-is when valid and unused.
    if validate_remote_name(distro).is_ok() && !existing_remotes.contains(distro) {
        return Ok(distro.to_owned());
    }

    // Sanitize disallowed characters to `-`, then suffix `-2`, `-3`, ...
    let sanitized: String = distro
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(['-', '.']);
    let base = if trimmed.is_empty() {
        "wsl".to_owned()
    } else {
        trimmed.to_owned()
    };
    if validate_remote_name(&base).is_ok() && !existing_remotes.contains(&base) {
        return Ok(base);
    }
    for index in 2..10_000u32 {
        let candidate = format!("{base}-{index}");
        if validate_remote_name(&candidate).is_ok() && !existing_remotes.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(WslServiceError::conflict(format!(
        "could not allocate a unique remote name for `{distro}`"
    )))
}

#[derive(Debug, Deserialize)]
struct DelegatedUpdateReport {
    outcome: String,
    #[serde(default)]
    current_version: Option<String>,
    #[serde(default)]
    target_version: Option<String>,
    #[serde(default)]
    manual_guidance: Option<DelegatedManualGuidance>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DelegatedManualGuidance {
    reason: String,
    message: String,
    #[serde(default)]
    suggested_command: Option<String>,
    #[serde(default)]
    release_url: Option<String>,
}

/// Parses stdout JSON from `shaman update --yes --json` into a structured
/// [`WslUpdateOutcome`].
pub(crate) fn parse_delegated_update_output(
    stdout: &[u8],
    stderr: &[u8],
    exit_code: Option<i32>,
) -> WslUpdateOutcome {
    let out_text = decode_wsl_output(stdout);
    // Find the last JSON object line in stdout in case any stray output preceded it.
    let parsed = out_text
        .lines()
        .rev()
        .find_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('{') {
                serde_json::from_str::<DelegatedUpdateReport>(trimmed).ok()
            } else {
                None
            }
        })
        .or_else(|| serde_json::from_str::<DelegatedUpdateReport>(out_text.trim()).ok());

    if let Some(report) = parsed {
        let guidance = report.manual_guidance.map(|g| ManualGuidance {
            reason: match g.reason.as_str() {
                "externally_managed" => ManualReason::ExternallyManaged,
                "not_writable" => ManualReason::NotWritable,
                "updater_too_old" => ManualReason::UpdaterTooOld,
                "target_missing" => ManualReason::TargetMissing,
                "app_management_denied" => ManualReason::AppManagementDenied,
                _ => ManualReason::ExternallyManaged,
            },
            message: g.message,
            suggested_command: g.suggested_command,
            release_url: g.release_url,
        });
        return match report.outcome.as_str() {
            "updated" => WslUpdateOutcome::Updated {
                from_version: report.current_version,
                to_version: report.target_version,
            },
            "up_to_date" => WslUpdateOutcome::UpToDate {
                version: report.current_version,
            },
            "manual_only" => {
                let guidance = guidance.unwrap_or_else(|| ManualGuidance {
                    reason: ManualReason::ExternallyManaged,
                    message: report
                        .error
                        .unwrap_or_else(|| "this installation must be updated manually".to_owned()),
                    suggested_command: None,
                    release_url: None,
                });
                WslUpdateOutcome::ManualOnly { guidance }
            }
            "rolled_back" => WslUpdateOutcome::RolledBack {
                message: report
                    .error
                    .unwrap_or_else(|| "update rolled back to the previous version".to_owned()),
            },
            _ => WslUpdateOutcome::Failed {
                message: report
                    .error
                    .unwrap_or_else(|| format!("update did not complete ({})", report.outcome)),
                manual_guidance: guidance,
            },
        };
    }

    let err_text = decode_wsl_output(stderr);
    let detail = if !err_text.trim().is_empty() {
        err_text.trim().to_owned()
    } else if !out_text.trim().is_empty() {
        out_text.trim().to_owned()
    } else {
        format!(
            "shaman update exited with status {}",
            exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "unknown".to_owned())
        )
    };
    WslUpdateOutcome::Failed {
        message: detail,
        manual_guidance: None,
    }
}

enum ActiveJobKind {
    Setup(WslSetupPhase),
    Updating {
        phase: Option<String>,
        detail: Option<String>,
    },
}

struct ActiveJob {
    kind: ActiveJobKind,
    cancel_tx: watch::Sender<bool>,
    abort_handle: Option<tokio::task::AbortHandle>,
    consent_tx: Option<oneshot::Sender<WslIdentityConsentDecision>>,
}

#[derive(Clone, Debug, Default)]
struct DistroMeta {
    paired_back: bool,
    installed_version: Option<String>,
    update_eligibility: Option<UpdateEligibility>,
    protocol_behind: bool,
    wsl_server_running: bool,
    broken_reason: Option<WslBrokenReason>,
    last_setup: Option<WslSetupOutcome>,
    last_update: Option<WslUpdateOutcome>,
}

struct ServiceState {
    host_state: WslHostState,
    discovered: Vec<WslDistroInfo>,
    has_discovered: bool,
    jobs: HashMap<String, ActiveJob>,
    meta: HashMap<String, DistroMeta>,
}

struct Inner {
    channel: String,
    windows_version: Version,
    release_build: bool,
    pairing_protocol: PairingProtocol,
    updater_access: UpdaterAccess,
    supervisor: WslSupervisor,
    serving: ServingController,
    identity: IdentityAdmin,
    operations: SessionOperations,
    settings: watch::Receiver<SettingsSnapshot>,
    env_wsl_binary: Option<String>,
    state: StdMutex<ServiceState>,
    listing: StdMutex<()>,
    snapshot_tx: watch::Sender<WslSnapshot>,
}

/// Windows Server-owned WSL2 orchestration service: owns discovery,
/// serialized per-distro bootstrap jobs, ADR-0096 identity consent, pair-back,
/// coordinated update detection, delegated updates, and live [`WslSnapshot`]
/// streaming.
#[derive(Clone)]
pub struct WslService {
    inner: Arc<Inner>,
}

impl WslService {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        channel: impl Into<String>,
        pairing_protocol: PairingProtocol,
        updater_access: UpdaterAccess,
        supervisor: WslSupervisor,
        serving: ServingController,
        identity: IdentityAdmin,
        operations: SessionOperations,
        settings: watch::Receiver<SettingsSnapshot>,
        env_wsl_binary: Option<String>,
    ) -> Self {
        let channel = channel.into();
        let windows_version = updater_access.running_version();
        let supported = supervisor.host().is_supported();
        let release_build = updater_access
            .source_for(channel == Channel::RELEASE)
            .is_some()
            || crate::runtime::this_build_ships();
        let initial_host = if supported {
            WslHostState::Ready { wsl_version: None }
        } else {
            WslHostState::Unsupported
        };
        let initial_snapshot = WslSnapshot {
            supported,
            channel: channel.clone(),
            windows_version: windows_version.to_string(),
            release_build,
            host: initial_host.clone(),
            distros: Vec::new(),
        };
        let (snapshot_tx, _) = watch::channel(initial_snapshot);
        let service = Self {
            inner: Arc::new(Inner {
                channel,
                windows_version,
                release_build,
                pairing_protocol,
                updater_access,
                supervisor,
                serving,
                identity,
                operations,
                settings,
                env_wsl_binary,
                state: StdMutex::new(ServiceState {
                    host_state: initial_host,
                    discovered: Vec::new(),
                    has_discovered: false,
                    jobs: HashMap::new(),
                    meta: HashMap::new(),
                }),
                listing: StdMutex::new(()),
                snapshot_tx,
            }),
        };
        service.publish_snapshot();
        service
    }

    /// Reads `SHAMAN_WSL_BINARY` from the environment for production use.
    pub(crate) fn env_binary_from_process() -> Option<String> {
        std::env::var(WSL_BINARY_ENV)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    /// Subscribes to live [`WslSnapshot`] updates for `GET /v1/events`.
    pub fn subscribe(&self) -> watch::Receiver<WslSnapshot> {
        self.inner.snapshot_tx.subscribe()
    }

    /// Returns the latest cached [`WslSnapshot`] without running discovery.
    pub fn current_snapshot(&self) -> WslSnapshot {
        self.inner.snapshot_tx.borrow().clone()
    }

    /// Whether WSL management is supported on this Server (Windows production
    /// or cross-platform tests with an injected `WslHost`).
    pub fn is_supported(&self) -> bool {
        self.inner.supervisor.host().is_supported()
    }

    /// Starts background listeners keeping [`WslSnapshot`] in sync with
    /// [`WslSupervisor`] wake-gate changes and Remote listing changes, and
    /// optionally runs the one-shot post-self-update `__build-info` probe
    /// without waking stopped distros (Spec #1034 Section 6.3).
    pub fn spawn_background(
        &self,
        mut shutdown: watch::Receiver<bool>,
        committed_self_update: bool,
    ) {
        if !self.is_supported() {
            return;
        }
        let service = self.clone();
        let mut supervisor_changes = self.inner.supervisor.subscribe_changes();
        let mut remote_changes = self.inner.serving.redeemer().listing_changes();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return;
                        }
                    }
                    changed = supervisor_changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        {
                            let mut state = service
                                .inner
                                .state
                                .lock()
                                .expect("WSL service state lock is not poisoned");
                            for (distro, meta) in state.meta.iter_mut() {
                                if matches!(
                                    service.inner.supervisor.wake_state(distro),
                                    Some(
                                        WslWakeState::ManuallyStopped
                                            | WslWakeState::ExternallyStopped
                                            | WslWakeState::Missing
                                    )
                                ) {
                                    meta.wsl_server_running = false;
                                }
                            }
                        }
                        service.publish_snapshot();
                    }
                    changed = remote_changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        service.publish_snapshot();
                    }
                }
            }
        });

        if committed_self_update {
            let probe_service = self.clone();
            tokio::spawn(async move {
                probe_service.probe_running_distros_build_info().await;
            });
        }
    }

    /// Runs a one-shot non-waking `__build-info` probe against currently running
    /// configured WSL2 distros (called after Windows commits a self-update or on
    /// status refresh). Never wakes stopped distros.
    pub async fn probe_running_distros_build_info(&self) {
        if !self.is_supported() {
            return;
        }
        let records = self.inner.supervisor.records().list();
        if records.is_empty() {
            return;
        }
        let running: HashSet<String> = self
            .inner
            .supervisor
            .host()
            .list_running_distros()
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();

        let mut changed = false;
        for record in records {
            if !running.contains(&record.distro) {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .expect("WSL service state lock is not poisoned");
                if let Some(meta) = state.meta.get_mut(&record.distro)
                    && meta.wsl_server_running
                {
                    meta.wsl_server_running = false;
                    changed = true;
                }
                continue;
            }
            if let Ok(Some(info)) = probe_build_info(
                self.inner.supervisor.host().as_ref(),
                &record.distro,
                &record.linux_executable,
            )
            .await
            {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .expect("WSL service state lock is not poisoned");
                let meta = state.meta.entry(record.distro.clone()).or_default();
                meta.installed_version = Some(info.version);
                meta.update_eligibility = Some(info.update_eligibility);
                changed = true;
            }
            // Non-waking health probe when Windows already supervises this distro
            // (`Running`), so a `Dormant` distro running only a user shell is never
            // woken into spawning a Shaman server.
            let mut server_running = matches!(
                self.inner.supervisor.wake_state(&record.distro),
                Some(WslWakeState::Running | WslWakeState::Starting)
            );
            if server_running
                && let Ok(probe) = self
                    .inner
                    .serving
                    .redeemer()
                    .probe_remote_with_facts(&record.remote_name)
                    .await
            {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .expect("WSL service state lock is not poisoned");
                let meta = state.meta.entry(record.distro.clone()).or_default();
                meta.protocol_behind = probe.health.status == RemoteStatus::Behind;
                if probe.health.status == RemoteStatus::Revoked {
                    meta.broken_reason = Some(WslBrokenReason::Revoked {
                        detail: "the WSL2 server revoked this pairing".to_owned(),
                    });
                } else if probe.wrong_pin_on_wsl {
                    meta.broken_reason = Some(WslBrokenReason::KeyMismatch {
                        detail: "the WSL2 server presented a different identity key".to_owned(),
                    });
                } else if probe.health.status == RemoteStatus::Available {
                    meta.broken_reason = None;
                }
                changed = true;
            }
            if !server_running
                && let Ok(out) = self
                    .inner
                    .supervisor
                    .host()
                    .run_command(WslCommand::exec(
                        &record.distro,
                        &record.linux_executable,
                        ["server", "status"],
                    ))
                    .await
                && out.success()
            {
                server_running = true;
            }
            {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .expect("WSL service state lock is not poisoned");
                let meta = state.meta.entry(record.distro.clone()).or_default();
                if meta.wsl_server_running != server_running {
                    meta.wsl_server_running = server_running;
                    changed = true;
                }
            }
        }
        if changed {
            self.publish_snapshot();
        }
    }

    /// Reads the current [`WslSnapshot`], optionally refreshing host/distro
    /// discovery and running non-waking `__build-info` probes on already-running
    /// paired distros. Never wakes stopped distros.
    pub async fn status(&self, refresh: bool) -> WslSnapshot {
        if !self.is_supported() {
            return self.current_snapshot();
        }
        let should_discover = refresh
            || !self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned")
                .has_discovered;
        if should_discover {
            self.refresh_discovery().await;
            if refresh {
                self.probe_running_distros_build_info().await;
            }
        }
        self.current_snapshot()
    }

    /// Re-runs non-waking host and distro discovery (`wsl --version` +
    /// `wsl --list --verbose`) and publishes the updated [`WslSnapshot`].
    pub async fn refresh_discovery(&self) {
        if !self.is_supported() {
            return;
        }
        let host = self.inner.supervisor.host();
        let (host_state, distros) = match host.host_status().await {
            WslHostStatus::Unsupported => (WslHostState::Unsupported, Vec::new()),
            WslHostStatus::NotInstalled { detail } => {
                (WslHostState::NotInstalled { detail }, Vec::new())
            }
            WslHostStatus::LegacyInbox { detail } => {
                (WslHostState::LegacyInboxWsl { detail }, Vec::new())
            }
            WslHostStatus::Ready { wsl_version } => match host.list_distros().await {
                Ok(distros) if distros.is_empty() => {
                    (WslHostState::NoDistros { wsl_version }, Vec::new())
                }
                Ok(distros) => (WslHostState::Ready { wsl_version }, distros),
                Err(_) => (WslHostState::NoDistros { wsl_version }, Vec::new()),
            },
        };
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            state.host_state = host_state;
            state.discovered = distros;
            state.has_discovered = true;
        }
        self.publish_snapshot();
    }

    /// Starts (or attaches to) the serialized per-distro bootstrap job.
    pub async fn start_setup(
        &self,
        mut request: WslSetupRequest,
    ) -> Result<WslSetupStartResponse, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        // Always refresh host/distro discovery without waking stopped distros so
        // default-distro resolution and WSL1 checks see live state.
        self.refresh_discovery().await;

        let target_distro = {
            let state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            match &state.host_state {
                WslHostState::Unsupported => return Err(WslServiceError::unsupported()),
                WslHostState::NotInstalled { detail } => {
                    return Err(WslServiceError::conflict(format!(
                        "WSL is not installed ({detail}); run `wsl --install` to install WSL2"
                    )));
                }
                WslHostState::LegacyInboxWsl { detail } => {
                    return Err(WslServiceError::conflict(format!(
                        "legacy inbox WSL is installed ({detail}); run `wsl --update` to upgrade to Store/MSI WSL"
                    )));
                }
                WslHostState::NoDistros { .. } => {
                    return Err(WslServiceError::not_found(
                        "no WSL distributions are installed; run `wsl --install -d Ubuntu`",
                    ));
                }
                WslHostState::Ready { .. } => {}
            }

            if let Some(explicit) = request
                .distro
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                let Some(info) = state.discovered.iter().find(|d| d.name == explicit) else {
                    return Err(WslServiceError::not_found(format!(
                        "WSL distribution `{explicit}` was not found"
                    )));
                };
                if !info.is_wsl2() {
                    return Err(WslServiceError::invalid(format!(
                        "WSL distribution `{explicit}` is WSL1, which is not supported; convert it with `wsl --set-version {explicit} 2`"
                    )));
                }
                explicit.to_owned()
            } else {
                let Some(default_distro) = state.discovered.iter().find(|d| d.is_default) else {
                    return Err(WslServiceError::not_found(
                        "no default WSL distribution was found; pass a distro name or install one with `wsl --install -d Ubuntu`",
                    ));
                };
                if !default_distro.is_wsl2() {
                    return Err(WslServiceError::invalid(format!(
                        "default WSL distribution `{}` is WSL1, which is not supported; convert it with `wsl --set-version {} 2`",
                        default_distro.name, default_distro.name
                    )));
                }
                default_distro.name.clone()
            }
        };
        request.distro = Some(target_distro.clone());

        // Serialize per distro: if a setup job is already active, attach to it.
        let (cancel_tx, cancel_rx) = watch::channel(false);
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            if let Some(existing) = state.jobs.get(&target_distro) {
                match &existing.kind {
                    ActiveJobKind::Setup(_) => {
                        drop(state);
                        return Ok(WslSetupStartResponse {
                            distro: target_distro,
                            attached: true,
                            snapshot: self.current_snapshot(),
                        });
                    }
                    ActiveJobKind::Updating { .. } => {
                        return Err(WslServiceError::conflict(format!(
                            "an update is currently in progress for `{target_distro}`"
                        )));
                    }
                }
            }
            state
                .meta
                .entry(target_distro.clone())
                .or_default()
                .last_setup = None;
            state.jobs.insert(
                target_distro.clone(),
                ActiveJob {
                    kind: ActiveJobKind::Setup(WslSetupPhase::Preflight),
                    cancel_tx,
                    abort_handle: None,
                    consent_tx: None,
                },
            );
        }
        self.publish_snapshot();

        let service = self.clone();
        let distro_for_task = target_distro.clone();
        let handle = tokio::spawn(async move {
            service
                .run_setup_job(distro_for_task, request, cancel_rx)
                .await;
        });
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            if let Some(job) = state.jobs.get_mut(&target_distro) {
                job.abort_handle = Some(handle.abort_handle());
            }
        }

        Ok(WslSetupStartResponse {
            distro: target_distro,
            attached: false,
            snapshot: self.current_snapshot(),
        })
    }

    /// Cancels an active setup job for `distro`, aborting any in-flight
    /// download or subprocess cleanly.
    pub async fn cancel_setup(&self, distro: &str) -> Result<WslSnapshot, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        let removed = {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            let Some(job) = state.jobs.get(distro) else {
                drop(state);
                return Ok(self.current_snapshot());
            };
            if !matches!(job.kind, ActiveJobKind::Setup(_)) {
                return Err(WslServiceError::conflict(format!(
                    "no setup job is active for `{distro}`"
                )));
            }
            let job = state.jobs.remove(distro).expect("checked above");
            state.meta.entry(distro.to_owned()).or_default().last_setup =
                Some(WslSetupOutcome::Cancelled);
            job
        };
        let _ = removed.cancel_tx.send(true);
        if let Some(tx) = removed.consent_tx {
            let _ = tx.send(WslIdentityConsentDecision {
                target: WslIdentityConsentTarget::WslDistro,
                allow_tier: None,
            });
        }
        if let Some(abort) = removed.abort_handle {
            abort.abort();
        }
        self.publish_snapshot();
        Ok(self.current_snapshot())
    }

    /// Answers a pending ADR-0096 identity-consent prompt for `distro`.
    /// Validates that `decision.target` matches the pending prompt's target so
    /// WSL2 distro consent and Windows host consent can never be conflated.
    pub async fn submit_identity_consent(
        &self,
        distro: &str,
        decision: WslIdentityConsentDecision,
    ) -> Result<WslSnapshot, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        let consent_tx = {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            let Some(job) = state.jobs.get_mut(distro) else {
                return Err(WslServiceError::conflict(format!(
                    "no setup job is awaiting identity consent for `{distro}`"
                )));
            };
            let ActiveJobKind::Setup(WslSetupPhase::AwaitingIdentityConsent { prompt }) = &job.kind
            else {
                return Err(WslServiceError::conflict(format!(
                    "setup for `{distro}` is not awaiting identity consent"
                )));
            };
            if prompt.target != decision.target {
                return Err(WslServiceError::invalid(format!(
                    "consent target mismatch: pending prompt is for {:?}, not {:?}",
                    prompt.target, decision.target
                )));
            }
            job.consent_tx.take().ok_or_else(|| {
                WslServiceError::conflict(format!(
                    "identity consent for `{distro}` was already answered"
                ))
            })?
        };
        let _ = consent_tx.send(decision);
        // Yield once so the job task can transition out of AwaitingIdentityConsent.
        tokio::task::yield_now().await;
        Ok(self.current_snapshot())
    }

    /// Explicitly wakes a configured WSL2 distro (`WakeDemand::ExplicitUser`),
    /// overriding `Dormant`, `ExternallyStopped`, and `ManuallyStopped`.
    pub async fn start_distro(&self, distro: &str) -> Result<WslSnapshot, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        if self.inner.supervisor.records().by_distro(distro).is_none() {
            return Err(WslServiceError::not_found(format!(
                "WSL2 distro `{distro}` is not configured"
            )));
        }
        if let Err(failure) = self
            .inner
            .supervisor
            .wake_distro(distro, WakeDemand::ExplicitUser)
            .await
        {
            self.record_wake_failure_meta(distro, &failure);
            self.publish_snapshot();
            return Err(WslServiceError {
                code: failure.code,
                message: failure.message,
                identity_problem: None,
            });
        }
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            state
                .meta
                .entry(distro.to_owned())
                .or_default()
                .broken_reason = None;
        }
        self.publish_snapshot();
        Ok(self.current_snapshot())
    }

    /// Completes or retries `WSL2 -> Windows` pair-back independently for an
    /// already-configured WSL2 distro.
    pub async fn pair_back(
        &self,
        distro: &str,
        request: WslPairBackRequest,
    ) -> Result<WslPairBackResponse, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        let Some(record) = self.inner.supervisor.records().by_distro(distro) else {
            return Err(WslServiceError::not_found(format!(
                "WSL2 distro `{distro}` is not configured"
            )));
        };
        // Ensure distro is running and VmId is fresh before binding Windows AF_HYPERV.
        if let Err(failure) = self
            .inner
            .supervisor
            .wake_distro(distro, WakeDemand::ExplicitUser)
            .await
        {
            self.record_wake_failure_meta(distro, &failure);
            self.publish_snapshot();
            return Err(WslServiceError {
                code: failure.code,
                message: failure.message,
                identity_problem: None,
            });
        }

        let windows_remote_name = self
            .execute_pair_back(
                distro,
                &record.linux_executable,
                request.windows_remote_name.as_deref(),
            )
            .await?;

        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            let meta = state.meta.entry(distro.to_owned()).or_default();
            meta.paired_back = true;
            if let Some(WslSetupOutcome::Completed { handoff }) = meta.last_setup.as_mut() {
                handoff.paired_back = true;
                handoff.pair_back_error = None;
            }
        }
        self.publish_snapshot();

        Ok(WslPairBackResponse {
            distro: distro.to_owned(),
            windows_remote_name,
            snapshot: self.current_snapshot(),
        })
    }

    /// Checks whether a Shaman Server is currently running inside `distro`
    /// without waking stopped distributions or launching a dormant Server.
    async fn is_wsl_server_running_non_waking(
        &self,
        distro: &str,
        record: &WslDistroRecord,
    ) -> bool {
        if matches!(
            self.inner.supervisor.wake_state(distro),
            Some(WslWakeState::Running | WslWakeState::Starting)
        ) {
            return true;
        }
        let running = self
            .inner
            .supervisor
            .host()
            .list_running_distros()
            .await
            .unwrap_or_default();
        if !running.iter().any(|name| name == distro) {
            return false;
        }
        self.inner
            .supervisor
            .host()
            .run_command(WslCommand::exec(
                distro,
                &record.linux_executable,
                ["server", "status"],
            ))
            .await
            .is_ok_and(|out| out.success())
    }

    /// Delegates an explicit Windows-side update to
    /// `wsl.exe -d <distro> -- <recorded_shaman_path> update --yes --json`,
    /// streaming `WslDistroState::Updating` and the structured outcome into
    /// [`WslSnapshot`].
    pub async fn update_distro(
        &self,
        distro: &str,
        request: WslUpdateRequest,
    ) -> Result<WslUpdateResponse, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        let Some(record) = self.inner.supervisor.records().by_distro(distro) else {
            return Err(WslServiceError::not_found(format!(
                "WSL2 distro `{distro}` is not configured"
            )));
        };

        // Never silently restart a running WSL2 Server without explicit `yes: true`.
        if !request.yes && self.is_wsl_server_running_non_waking(distro, &record).await {
            return Err(WslServiceError::conflict(format!(
                "updating restarts the running Shaman server in `{distro}`; re-run with `--yes` \
                 to proceed"
            )));
        }

        let (cancel_tx, mut cancelled) = watch::channel(false);
        let update = cancel_tx.clone();
        // Serialize per distro against active setup or update jobs.
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            if state.jobs.contains_key(distro) {
                return Err(WslServiceError::conflict(format!(
                    "an operation is already in progress for `{distro}`"
                )));
            }
            state.jobs.insert(
                distro.to_owned(),
                ActiveJob {
                    kind: ActiveJobKind::Updating {
                        phase: Some("updating".to_owned()),
                        detail: Some(format!(
                            "running `{} update --yes --json`",
                            record.linux_executable
                        )),
                    },
                    cancel_tx,
                    abort_handle: None,
                    consent_tx: None,
                },
            );
        }
        self.publish_snapshot();

        let host = self.inner.supervisor.host();
        let command = WslCommand::exec(
            distro,
            &record.linux_executable,
            ["update", "--yes", "--json"],
        );
        let output = tokio::select! {
            biased;
            _ = cancelled.changed() => return Err(WslServiceError::conflict("Distribution was removed")),
            result = host.run_command(command) => result,
        };

        let outcome = match output {
            Ok(out) => parse_delegated_update_output(&out.stdout, &out.stderr, out.exit_code),
            Err(error) => WslUpdateOutcome::Failed {
                message: error.to_string(),
                manual_guidance: None,
            },
        };

        // If the update succeeded, re-probe `__build-info` to refresh cached version.
        let refreshed_info = if matches!(
            outcome,
            WslUpdateOutcome::Updated { .. } | WslUpdateOutcome::UpToDate { .. }
        ) {
            tokio::select! {
                biased;
                _ = cancelled.changed() => return Err(WslServiceError::conflict("Distribution was removed")),
                result = probe_build_info(host.as_ref(), distro, &record.linux_executable) => result.ok().flatten(),
            }
        } else {
            None
        };

        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            if !state
                .jobs
                .get(distro)
                .is_some_and(|job| job.cancel_tx.same_channel(&update))
            {
                return Err(WslServiceError::conflict("Distribution was removed"));
            }
            state.jobs.remove(distro);
            let meta = state.meta.entry(distro.to_owned()).or_default();
            if let Some(info) = refreshed_info {
                meta.installed_version = Some(info.version);
                meta.update_eligibility = Some(info.update_eligibility);
                meta.protocol_behind = false;
            } else if let WslUpdateOutcome::Updated {
                to_version: Some(ref ver),
                ..
            } = outcome
            {
                meta.installed_version = Some(ver.clone());
                meta.protocol_behind = false;
            }
            meta.last_update = Some(outcome.clone());
        }
        self.publish_snapshot();

        Ok(WslUpdateResponse {
            distro: distro.to_owned(),
            outcome,
            snapshot: self.current_snapshot(),
        })
    }

    /// Non-destructively disconnects a configured WSL2 distro on Windows:
    /// withdraws the Pairing on Windows (notifying WSL2 if reachable), stops
    /// only the `wsl.exe` anchor, and clears Windows's channel-local record
    /// while leaving the Linux binary, Sessions/DB, identity key, WSL listener
    /// state, and reverse `WSL2 -> Windows` Pairing intact.
    pub async fn remove_distro(&self, distro: &str) -> Result<WslSnapshot, WslServiceError> {
        if !self.is_supported() {
            return Err(WslServiceError::unsupported());
        }
        let Some(record) = self.inner.supervisor.records().by_distro(distro) else {
            return Err(WslServiceError::not_found(format!(
                "WSL2 distro `{distro}` is not configured"
            )));
        };
        match self.remove_reviewed_distro(&record.remote_name, None).await {
            Ok(_) => {}
            Err(failure) if failure.code == SessionErrorCode::RemoteNotFound => {
                // The dedicated distro route can also forget a broken association.
                self.forget_distribution(&record.remote_name).await;
            }
            Err(failure) => {
                return Err(WslServiceError {
                    code: failure.code,
                    message: failure.message,
                    identity_problem: failure.identity_problem,
                });
            }
        }
        Ok(self.current_snapshot())
    }

    /// Both removal routes use the same withdrawal and supervision cleanup.
    /// A stale review must not cancel a replacement machine's job.
    pub(crate) async fn remove_reviewed_distro(
        &self,
        name: &str,
        fingerprint: Option<&str>,
    ) -> Result<crate::protocol::RemoteRemoval, crate::pairing::PairingFailure> {
        let removal = self
            .inner
            .serving
            .redeemer()
            .remove_reviewed_remote(name, fingerprint)
            .await?;
        self.forget_distribution(name).await;
        Ok(removal)
    }

    async fn forget_distribution(&self, name: &str) {
        let record = match self.inner.supervisor.on_remote_removed(name).await {
            Ok(Some(record)) => record,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(remote = %name, "could not clear WSL distro record after remote removal: {error:#}");
                return;
            }
        };
        let job = {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            state.meta.remove(&record.distro);
            state.jobs.remove(&record.distro)
        };
        if let Some(job) = job {
            let _ = job.cancel_tx.send(true);
            if let Some(abort) = job.abort_handle {
                abort.abort();
            }
        }
        self.publish_snapshot();
    }

    // -----------------------------------------------------------------------
    // Internal bootstrap job execution
    // -----------------------------------------------------------------------

    async fn run_setup_job(
        &self,
        distro: String,
        request: WslSetupRequest,
        cancel_rx: watch::Receiver<bool>,
    ) {
        let result = self
            .run_setup_job_inner(&distro, &request, cancel_rx.clone())
            .await;

        // Only write terminal outcome if the job was not already removed by `cancel_setup`.
        let mut state = self
            .inner
            .state
            .lock()
            .expect("WSL service state lock is not poisoned");
        let still_active = state
            .jobs
            .get(&distro)
            .is_some_and(|job| matches!(job.kind, ActiveJobKind::Setup(_)));
        if !still_active {
            return;
        }
        state.jobs.remove(&distro);
        let outcome = match result {
            Ok(handoff) => {
                let meta = state.meta.entry(distro.clone()).or_default();
                meta.paired_back = handoff.paired_back;
                meta.broken_reason = None;
                WslSetupOutcome::Completed { handoff }
            }
            Err(JobAbort::Cancelled) => WslSetupOutcome::Cancelled,
            Err(JobAbort::Failed(failure)) => WslSetupOutcome::Failed {
                phase: failure.phase,
                message: failure.message,
                manual_guidance: failure.manual_guidance,
                identity_problem: failure.identity_problem,
            },
        };
        state.meta.entry(distro).or_default().last_setup = Some(outcome);
        drop(state);
        self.publish_snapshot();
    }

    async fn run_setup_job_inner(
        &self,
        distro: &str,
        request: &WslSetupRequest,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<WslPostSetupHandoff, JobAbort> {
        let check_cancelled = || -> Result<(), JobAbort> {
            if *cancel_rx.borrow() {
                Err(JobAbort::Cancelled)
            } else {
                Ok(())
            }
        };

        // Optional `Set up again` cleanup of a broken pairing.
        if request.reset_broken_pairing
            && let Some(existing) = self.inner.supervisor.records().by_distro(distro)
        {
            let _ = self
                .inner
                .serving
                .redeemer()
                .remove_remote(&existing.remote_name)
                .await;
            let _ = self
                .inner
                .supervisor
                .on_remote_removed(&existing.remote_name)
                .await;
        }

        // Idempotent re-run: if Windows -> WSL2 pairing already stands and is not broken,
        // skip Preflight / InstallingBinary / IdentityConsent / StartingServer / PairingToWsl
        // and jump straight to PairingBack (if needed) + post-setup probe!
        if let Some(existing) = self.inner.supervisor.records().by_distro(distro)
            && self
                .inner
                .serving
                .redeemer()
                .list_remotes()
                .iter()
                .any(|remote| remote.name == existing.remote_name)
        {
            check_cancelled()?;
            self.set_setup_phase(distro, WslSetupPhase::StartingServer);
            self.inner
                .supervisor
                .wake_distro(distro, WakeDemand::ExplicitUser)
                .await
                .map_err(|failure| JobAbort::failed("starting_server", failure.message))?;

            let home = probe_distro_home(self.inner.supervisor.host().as_ref(), distro).await;
            let (paired_back, pair_back_error) = self
                .maybe_pair_back_during_setup(
                    distro,
                    &existing.linux_executable,
                    request,
                    &cancel_rx,
                )
                .await?;
            let handoff = self
                .build_post_setup_handoff(
                    distro,
                    &existing.remote_name,
                    &existing.linux_executable,
                    &home,
                    paired_back,
                    pair_back_error,
                    request.update_path,
                )
                .await;
            return Ok(handoff);
        }

        // Phase 1: Preflight (arch + glibc floor + $HOME)
        self.set_setup_phase(distro, WslSetupPhase::Preflight);
        check_cancelled()?;
        let preflight: DistroPreflightEnv =
            probe_distro_preflight(self.inner.supervisor.host().as_ref(), distro)
                .await
                .map_err(JobAbort::from_delivery)?;
        check_cancelled()?;

        // Phase 2: InstallingBinary (official release vs dev channel)
        self.set_setup_phase(
            distro,
            WslSetupPhase::InstallingBinary {
                bytes_downloaded: None,
                total_bytes: None,
                detail: Some("checking existing installation".to_owned()),
            },
        );
        let service_for_progress = self.clone();
        let distro_for_progress = distro.to_owned();
        let resolved = ensure_linux_binary(
            self.inner.supervisor.host().as_ref(),
            distro,
            &self.inner.channel,
            self.inner.pairing_protocol,
            &self.inner.updater_access,
            request,
            self.inner.env_wsl_binary.as_deref(),
            &preflight,
            move |bytes_downloaded, total_bytes, detail| {
                service_for_progress.set_setup_phase(
                    &distro_for_progress,
                    WslSetupPhase::InstallingBinary {
                        bytes_downloaded,
                        total_bytes,
                        detail,
                    },
                );
            },
        )
        .await
        .map_err(JobAbort::from_delivery)?;
        check_cancelled()?;

        if let Some(version) = &resolved.version {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            state
                .meta
                .entry(distro.to_owned())
                .or_default()
                .installed_version = Some(version.clone());
        }

        // Phase 3A: Pre-flight ADR-0096 identity check inside WSL2 (BEFORE mutating serving state!)
        self.preflight_wsl_identity(distro, &resolved.executable, request, &cancel_rx)
            .await?;
        check_cancelled()?;

        // Phase 3B: Pre-flight ADR-0096 identity check on Windows host (STRICTLY SEPARATE step!)
        self.preflight_windows_identity(distro, &cancel_rx).await?;
        check_cancelled()?;

        // Phase 4: StartingServer (stdin-only `__wsl-enable-serving`, VmId query, hidden `__wsl-keep` anchor)
        self.set_setup_phase(distro, WslSetupPhase::StartingServer);
        let enabled = self
            .run_wsl_enable_serving_with_safety_net(
                distro,
                &resolved.executable,
                request,
                &cancel_rx,
            )
            .await?;
        check_cancelled()?;

        let vm_id = self
            .inner
            .supervisor
            .host()
            .query_vm_id(distro)
            .await
            .map_err(|error| JobAbort::failed("starting_server", error.to_string()))?;
        self.inner
            .serving
            .rebind_wsl_vm_id(Some(vm_id))
            .await
            .map_err(|error| {
                JobAbort::failed(
                    "starting_server",
                    format!("could not bind Windows WSL transport VmId: {error:#}"),
                )
            })?;

        let anchor = self
            .inner
            .supervisor
            .host()
            .spawn_anchor(distro, &resolved.executable, &self.inner.channel)
            .await
            .map_err(|error| JobAbort::failed("starting_server", error.to_string()))?;
        // Ensure any early return or task abort before `attach_running_distro`
        // terminates the uncommitted anchor instead of leaking it.
        let mut anchor_guard = UncommittedAnchorGuard::new(anchor);

        // Phase 5: PairingToWsl (redeem WSL-only Invite over AF_HYPERV)
        self.set_setup_phase(distro, WslSetupPhase::PairingToWsl);
        let existing_names: HashSet<String> = self
            .inner
            .serving
            .redeemer()
            .list_remotes()
            .into_iter()
            .map(|r| r.name)
            .collect();
        let remote_name = match choose_windows_remote_name(
            distro,
            request.remote_name.as_deref(),
            &existing_names,
        ) {
            Ok(name) => name,
            Err(err) => {
                anchor_guard.kill_now().await;
                return Err(JobAbort::failed("pairing_to_wsl", err.message));
            }
        };

        let redeem_result = self
            .redeem_on_windows_with_safety_net(
                distro,
                RedeemInviteRequest {
                    invite: enabled.invite,
                    name: Some(remote_name.clone()),
                    ways: enabled.ways,
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                &cancel_rx,
            )
            .await;

        let remote = match redeem_result {
            Ok(remote) => remote,
            Err(abort) => {
                // Clean up dangling anchor when pairing fails before committing.
                anchor_guard.kill_now().await;
                return Err(abort);
            }
        };

        // Persist `(distro, channel)` record and attach running anchor to WslSupervisor.
        let record = WslDistroRecord {
            distro: distro.to_owned(),
            remote_name: remote.name.clone(),
            vsock_port: enabled.port,
            linux_executable: resolved.executable.clone(),
        };
        let anchor = anchor_guard.take();
        if let Err(error) = self
            .inner
            .supervisor
            .attach_running_distro(record, anchor, Some(vm_id))
            .await
        {
            return Err(JobAbort::failed(
                "pairing_to_wsl",
                format!("could not persist WSL distro record: {error:#}"),
            ));
        }

        // Phase 6: PairingBack (automatic by default; opt-out via `pair_back: false`;
        // failures leave Windows -> WSL2 standing and allow independent retry!)
        let (paired_back, pair_back_error) = self
            .maybe_pair_back_during_setup(distro, &resolved.executable, request, &cancel_rx)
            .await?;

        // Post-setup probe: remote ProviderInventory / ModelCatalog + login PATH check
        let handoff = self
            .build_post_setup_handoff(
                distro,
                &remote.name,
                &resolved.executable,
                &preflight.home,
                paired_back,
                pair_back_error,
                request.update_path,
            )
            .await;

        Ok(handoff)
    }

    async fn preflight_wsl_identity(
        &self,
        distro: &str,
        linux_executable: &str,
        request: &WslSetupRequest,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<(), JobAbort> {
        let output = self
            .inner
            .supervisor
            .host()
            .run_command(WslCommand::exec(
                distro,
                linux_executable,
                ["server", "identity", "status", "--json", "--probe"],
            ))
            .await
            .map_err(|error| JobAbort::failed("awaiting_identity_consent", error.to_string()))?;

        if !output.success() {
            let stderr = decode_wsl_output(&output.stderr);
            let stdout = decode_wsl_output(&output.stdout);
            let detail = if !stderr.trim().is_empty() {
                stderr.trim().to_owned()
            } else if !stdout.trim().is_empty() {
                stdout.trim().to_owned()
            } else {
                format!(
                    "could not read WSL2 identity status (exit {:?})",
                    output.exit_code
                )
            };
            // Check if stdout/stderr carried a structured `IdentityKeyProblem`.
            let problem = serde_json::from_str::<IdentityKeyProblem>(stdout.trim())
                .ok()
                .or_else(|| {
                    Some(IdentityKeyProblem {
                        disposition: if detail.to_ascii_lowercase().contains("permanently")
                            || detail.to_ascii_lowercase().contains("lost")
                            || detail.to_ascii_lowercase().contains("reset")
                        {
                            IdentityProblemDisposition::ConfirmedPermanentLoss
                        } else {
                            IdentityProblemDisposition::RemediationOnly
                        },
                        hardware_backend: None,
                        cause: detail.clone(),
                        remediation: "Run `shaman server identity status` inside WSL2 to inspect \
                                      and resolve the existing identity key error."
                            .to_owned(),
                        blast_radius: None,
                    })
                });
            return Err(JobAbort::failed_with_identity(
                "awaiting_identity_consent",
                detail,
                problem,
            ));
        }

        let status: IdentityStatus = serde_json::from_slice(&output.stdout).map_err(|error| {
            JobAbort::failed(
                "awaiting_identity_consent",
                format!("could not decode WSL2 identity status JSON: {error}"),
            )
        })?;

        match classify_identity_status(&status, None, WslIdentityConsentTarget::WslDistro, distro) {
            IdentityPreflightAction::Proceed => Ok(()),
            IdentityPreflightAction::Fail { message, problem } => Err(
                JobAbort::failed_with_identity("awaiting_identity_consent", message, Some(problem)),
            ),
            IdentityPreflightAction::NeedsConsent(prompt) => {
                // Non-interactive CLI flag applies strictly to WSL2 distro (never Windows).
                if let Some(requested_tier) = request.allow_wsl_software_identity {
                    if requested_tier == SoftwareFallbackTier::System
                        && prompt.tier == SoftwareFallbackTier::File
                    {
                        return Err(JobAbort::failed(
                            "awaiting_identity_consent",
                            format!(
                                "the platform credential store is unavailable inside `{distro}`; \
                                 pass `--allow-software-identity file` to explicitly allow an \
                                 owner-only file"
                            ),
                        ));
                    }
                    self.apply_wsl_allow_software(distro, linux_executable, requested_tier)
                        .await?;
                    return Ok(());
                }

                // Interactive pause for guarded confirmation.
                let decision = self
                    .await_identity_consent(distro, prompt, cancel_rx)
                    .await?;
                let Some(tier) = decision.allow_tier else {
                    return Err(JobAbort::Cancelled);
                };
                self.apply_wsl_allow_software(distro, linux_executable, tier)
                    .await
            }
        }
    }

    async fn apply_wsl_allow_software(
        &self,
        distro: &str,
        linux_executable: &str,
        tier: SoftwareFallbackTier,
    ) -> Result<(), JobAbort> {
        let tier_arg = match tier {
            SoftwareFallbackTier::System => "system",
            SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => "file",
        };
        let output = self
            .inner
            .supervisor
            .host()
            .run_command(WslCommand::exec(
                distro,
                linux_executable,
                ["server", "identity", "allow-software", tier_arg],
            ))
            .await
            .map_err(|error| JobAbort::failed("awaiting_identity_consent", error.to_string()))?;
        if !output.success() {
            let stderr = decode_wsl_output(&output.stderr);
            return Err(JobAbort::failed(
                "awaiting_identity_consent",
                format!(
                    "could not allow software identity inside `{distro}`: {}",
                    stderr.trim()
                ),
            ));
        }
        Ok(())
    }

    async fn preflight_windows_identity(
        &self,
        distro: &str,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<(), JobAbort> {
        let standing = self.inner.identity.standing().borrow().clone();
        let standing_problem = standing
            .runtime_permanent_failure
            .as_ref()
            .or(standing.startup_serving_blocked.as_ref());
        let status = self.inner.identity.status(true).await.map_err(|error| {
            if let Some(unavailable) = IdentityKeyUnavailable::within(&error) {
                let problem = *self
                    .inner
                    .identity
                    .for_own_clients(Box::new(unavailable.problem()));
                JobAbort::failed_with_identity(
                    "awaiting_identity_consent",
                    unavailable.to_string(),
                    Some(problem),
                )
            } else {
                JobAbort::failed(
                    "awaiting_identity_consent",
                    format!("could not read Windows identity status: {error:#}"),
                )
            }
        })?;

        match classify_identity_status(
            &status,
            standing_problem,
            WslIdentityConsentTarget::WindowsHost,
            distro,
        ) {
            IdentityPreflightAction::Proceed => Ok(()),
            IdentityPreflightAction::Fail { message, problem } => Err(
                JobAbort::failed_with_identity("awaiting_identity_consent", message, Some(problem)),
            ),
            IdentityPreflightAction::NeedsConsent(prompt) => {
                // Strictly separate step for Windows host — NEVER auto-applied from
                // `request.allow_wsl_software_identity`!
                let decision = self
                    .await_identity_consent(distro, prompt, cancel_rx)
                    .await?;
                let Some(tier) = decision.allow_tier else {
                    return Err(JobAbort::Cancelled);
                };
                self.inner
                    .identity
                    .allow_software(tier, false)
                    .await
                    .map_err(|error| {
                        JobAbort::failed(
                            "awaiting_identity_consent",
                            format!("could not allow software identity on Windows: {error:#}"),
                        )
                    })?;
                Ok(())
            }
        }
    }

    async fn await_identity_consent(
        &self,
        distro: &str,
        prompt: WslIdentityConsentPrompt,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<WslIdentityConsentDecision, JobAbort> {
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            let Some(job) = state.jobs.get_mut(distro) else {
                return Err(JobAbort::Cancelled);
            };
            job.kind = ActiveJobKind::Setup(WslSetupPhase::AwaitingIdentityConsent { prompt });
            job.consent_tx = Some(tx);
        }
        self.publish_snapshot();

        let mut cancel_watch = cancel_rx.clone();
        tokio::select! {
            decision = rx => {
                decision.map_err(|_| JobAbort::Cancelled)
            }
            _ = cancel_watch.wait_for(|cancelled| *cancelled) => {
                Err(JobAbort::Cancelled)
            }
        }
    }

    async fn run_wsl_enable_serving_with_safety_net(
        &self,
        distro: &str,
        linux_executable: &str,
        request: &WslSetupRequest,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<WslEnableServingOutput, JobAbort> {
        let payload = serde_json::to_vec(&WslEnableServingInput {
            distro: Some(distro.to_owned()),
        })
        .expect("WslEnableServingInput serializes");

        for attempt in 0..2 {
            let output = self
                .inner
                .supervisor
                .host()
                .run_command(
                    WslCommand::exec(distro, linux_executable, [WSL_ENABLE_SERVING_COMMAND])
                        .with_stdin(payload.clone()),
                )
                .await
                .map_err(|error| JobAbort::failed("starting_server", error.to_string()))?;

            if output.success() {
                let parsed: WslEnableServingOutput = serde_json::from_slice(&output.stdout)
                    .map_err(|error| {
                        JobAbort::failed(
                            "starting_server",
                            format!("could not decode WSL serving output: {error}"),
                        )
                    })?;
                return Ok(parsed);
            }

            let stderr = decode_wsl_output(&output.stderr);
            // Reactive ADR-0096 safety net: if `__wsl-enable-serving` hit an
            // identity refusal (e.g. race or `store_refused_fallback`), re-check
            // identity status once before failing.
            if attempt == 0
                && (stderr.contains("allow-software") || stderr.contains("identity key"))
            {
                let before = self
                    .inner
                    .supervisor
                    .host()
                    .run_command(WslCommand::exec(
                        distro,
                        linux_executable,
                        ["server", "identity", "status", "--json", "--probe"],
                    ))
                    .await
                    .ok()
                    .filter(|out| out.success())
                    .and_then(|out| serde_json::from_slice::<IdentityStatus>(&out.stdout).ok());
                if let Some(status) = before
                    && let IdentityPreflightAction::NeedsConsent(prompt) = classify_identity_status(
                        &status,
                        None,
                        WslIdentityConsentTarget::WslDistro,
                        distro,
                    )
                {
                    if let Some(requested_tier) = request.allow_wsl_software_identity {
                        if requested_tier == SoftwareFallbackTier::System
                            && prompt.tier == SoftwareFallbackTier::File
                        {
                            return Err(JobAbort::failed("starting_server", stderr.trim()));
                        }
                        self.apply_wsl_allow_software(distro, linux_executable, requested_tier)
                            .await?;
                    } else {
                        let decision = self
                            .await_identity_consent(distro, prompt, cancel_rx)
                            .await?;
                        let Some(tier) = decision.allow_tier else {
                            return Err(JobAbort::Cancelled);
                        };
                        self.apply_wsl_allow_software(distro, linux_executable, tier)
                            .await?;
                    }
                    self.set_setup_phase(distro, WslSetupPhase::StartingServer);
                    continue;
                }
            }
            return Err(JobAbort::failed(
                "starting_server",
                format!(
                    "could not enable WSL2 serving inside `{distro}`: {}",
                    stderr.trim()
                ),
            ));
        }
        unreachable!("loop returns on attempt 1")
    }

    async fn redeem_on_windows_with_safety_net(
        &self,
        distro: &str,
        request: RedeemInviteRequest,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<Remote, JobAbort> {
        for attempt in 0..2 {
            match self
                .inner
                .serving
                .redeemer()
                .redeem_invite(request.clone())
                .await
            {
                Ok(remote) => return Ok(remote),
                Err(failure) => {
                    if attempt == 0
                        && let Some(problem) = failure.identity_problem.as_deref()
                        && let IdentityProblemDisposition::FallbackEligible {
                            strongest_software_tier,
                        } = problem.disposition
                    {
                        let prompt = WslIdentityConsentPrompt {
                            target: WslIdentityConsentTarget::WindowsHost,
                            kind: WslIdentityConsentKind::FallbackEligible,
                            distro: distro.to_owned(),
                            tier: strongest_software_tier,
                            hardware_backend: problem.hardware_backend.clone(),
                            cause: problem.cause.clone(),
                            remediation: (!problem.remediation.is_empty())
                                .then(|| problem.remediation.clone()),
                        };
                        let decision = self
                            .await_identity_consent(distro, prompt, cancel_rx)
                            .await?;
                        let Some(tier) = decision.allow_tier else {
                            return Err(JobAbort::Cancelled);
                        };
                        self.inner
                            .identity
                            .allow_software(tier, false)
                            .await
                            .map_err(|error| {
                                JobAbort::failed(
                                    "awaiting_identity_consent",
                                    format!(
                                        "could not allow software identity on Windows: {error:#}"
                                    ),
                                )
                            })?;
                        self.set_setup_phase(distro, WslSetupPhase::PairingToWsl);
                        continue;
                    }
                    return Err(JobAbort::failed_with_identity(
                        "pairing_to_wsl",
                        failure.message,
                        failure.identity_problem.map(|p| *p),
                    ));
                }
            }
        }
        unreachable!("loop returns on attempt 1")
    }

    async fn maybe_pair_back_during_setup(
        &self,
        distro: &str,
        linux_executable: &str,
        request: &WslSetupRequest,
        cancel_rx: &watch::Receiver<bool>,
    ) -> Result<(bool, Option<String>), JobAbort> {
        if !request.pair_back {
            return Ok((false, None));
        }
        if *cancel_rx.borrow() {
            return Err(JobAbort::Cancelled);
        }
        self.set_setup_phase(distro, WslSetupPhase::PairingBack);
        match self
            .execute_pair_back(
                distro,
                linux_executable,
                request.windows_remote_name.as_deref(),
            )
            .await
        {
            Ok(_) => Ok((true, None)),
            Err(error) => {
                // Spec Section 8.2: if PairingToWsl succeeded and PairingBack fails,
                // keep Windows -> WSL2 standing and allow independent pair-back retry!
                tracing::warn!("WSL2 pair-back for `{distro}` failed: {}", error.message);
                Ok((false, Some(error.message)))
            }
        }
    }

    /// Enables Windows's host-only `AF_HYPERV` listener bound to the live `VmId`
    /// (leaving `serving.listener` and `serving.relays` untouched when Serving
    /// is already running, and keeping `serving.listener = false` when turning
    /// Serving on from off), issues a WSL-only Invite on Windows, and invokes
    /// `shaman __wsl-redeem` via stdin inside `distro`.
    async fn execute_pair_back(
        &self,
        distro: &str,
        linux_executable: &str,
        windows_remote_name: Option<&str>,
    ) -> Result<String, WslServiceError> {
        let vm_id = self
            .inner
            .supervisor
            .host()
            .query_vm_id(distro)
            .await
            .map_err(|error| WslServiceError::conflict(error.to_string()))?;
        self.inner
            .serving
            .rebind_wsl_vm_id(Some(vm_id))
            .await
            .map_err(|error| {
                WslServiceError::conflict(format!(
                    "could not bind Windows AF_HYPERV listener to VmId: {error:#}"
                ))
            })?;

        // Ensure Windows host-only WSL serving is enabled without turning on LAN/Relays.
        let current_serving = self.inner.settings.borrow().settings.serving.clone();
        if !self.inner.serving.is_serving()
            && current_serving.listener
            && let Err(error) = self
                .inner
                .operations
                .change_setting(SettingMutation::ServingListener { value: Some(false) })
                .await
        {
            return Err(WslServiceError::conflict(error.to_string()));
        }

        let win_port = self
            .inner
            .serving
            .enable_wsl_serving(WslPortScope::WindowsHost {
                channel: &self.inner.channel,
            })
            .await
            .map_err(|error| {
                WslServiceError::conflict(format!(
                    "could not enable Windows WSL serving: {error:#}"
                ))
            })?;
        self.inner.supervisor.notify_watcher();

        if !self.inner.serving.is_serving() {
            match self
                .inner
                .operations
                .change_setting(SettingMutation::ServingEnabled { value: Some(true) })
                .await
            {
                Ok(changed) => {
                    if let Some(not_adopted) = changed.serving {
                        if let Some(problem) = not_adopted.identity_problem() {
                            return Err(WslServiceError::identity(
                                not_adopted.detail(),
                                *self.inner.identity.for_own_clients(Box::new(problem)),
                            ));
                        }
                        return Err(WslServiceError::conflict(not_adopted.detail()));
                    }
                }
                Err(error) => return Err(WslServiceError::conflict(error.to_string())),
            }
            self.inner.supervisor.notify_watcher();
        }

        let issued = self
            .inner
            .serving
            .issue_invite(IssueInviteRequest::offering(vec![Way::Wsl {
                port: win_port,
            }]))
            .await
            .map_err(|failure| WslServiceError {
                code: failure.code,
                message: failure.message,
                identity_problem: failure.identity_problem,
            })?;

        // Pass the Windows Invite strictly via stdin (ADR-0008: never in argv or logs).
        let redeem_input = WslRedeemInput {
            invite: issued.invite,
            name: windows_remote_name.map(str::to_owned),
            suffix_on_collision: windows_remote_name.is_none(),
        };
        let stdin_bytes = serde_json::to_vec(&redeem_input).expect("WslRedeemInput serializes");
        let output = self
            .inner
            .supervisor
            .host()
            .run_command(
                WslCommand::exec(distro, linux_executable, [WSL_REDEEM_COMMAND])
                    .with_stdin(stdin_bytes),
            )
            .await
            .map_err(|error| WslServiceError::conflict(error.to_string()))?;

        if !output.success() {
            let stderr = decode_wsl_output(&output.stderr);
            return Err(WslServiceError::conflict(format!(
                "could not redeem Windows invite inside `{distro}`: {}",
                stderr.trim()
            )));
        }
        let remote: Remote = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| Remote {
            edit_revision: Default::default(),
            name: windows_remote_name
                .unwrap_or(DEFAULT_WINDOWS_REMOTE_NAME)
                .to_owned(),
            fingerprint: String::new(),
            ways: vec![Way::Wsl { port: win_port }],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        });
        Ok(remote.name)
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_post_setup_handoff(
        &self,
        distro: &str,
        remote_name: &str,
        linux_executable: &str,
        home: &str,
        paired_back: bool,
        pair_back_error: Option<String>,
        update_path: bool,
    ) -> WslPostSetupHandoff {
        let host = self.inner.supervisor.host().as_ref();
        let mut on_login_path = check_login_path(host, distro, linux_executable, home).await;
        if update_path
            && !on_login_path
            && append_to_login_profile(host, distro, linux_executable)
                .await
                .is_ok()
        {
            on_login_path = check_login_path(host, distro, linux_executable, home).await;
        }
        let wsl_command = format_wsl_command(distro, linux_executable, home, on_login_path);

        let (enabled_available_providers, has_ready_provider, provider_probe_error) = match self
            .inner
            .operations
            .remote_model_catalog(remote_name)
            .await
        {
            Ok(catalog) => {
                let ready = count_enabled_available_providers(&catalog);
                (Some(ready), ready > 0, None)
            }
            Err(error) => (None, false, Some(format!("{error:?}"))),
        };

        WslPostSetupHandoff {
            distro: distro.to_owned(),
            remote_name: remote_name.to_owned(),
            paired_back,
            pair_back_error,
            linux_executable: linux_executable.to_owned(),
            on_login_path,
            wsl_command,
            enabled_available_providers,
            has_ready_provider,
            provider_probe_error,
        }
    }

    fn set_setup_phase(&self, distro: &str, phase: WslSetupPhase) {
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("WSL service state lock is not poisoned");
            if let Some(job) = state.jobs.get_mut(distro)
                && matches!(job.kind, ActiveJobKind::Setup(_))
            {
                job.kind = ActiveJobKind::Setup(phase);
            }
        }
        self.publish_snapshot();
    }

    fn record_wake_failure_meta(&self, distro: &str, failure: &WslWakeError) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("WSL service state lock is not poisoned");
        let meta = state.meta.entry(distro.to_owned()).or_default();
        if failure.key_mismatch {
            meta.broken_reason = Some(WslBrokenReason::KeyMismatch {
                detail: failure.message.clone(),
            });
        } else if failure.code == SessionErrorCode::PairingAuthenticationFailed {
            meta.broken_reason = Some(WslBrokenReason::Revoked {
                detail: failure.message.clone(),
            });
        } else if failure.code == SessionErrorCode::PairingServerBehind {
            meta.protocol_behind = true;
        }
    }

    /// Serialize the two halves of a remote rename with snapshot publication.
    pub(crate) fn with_stable_listing<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self.inner.listing.lock().expect("WSL listing lock");
        f()
    }

    fn publish_snapshot(&self) {
        self.with_stable_listing(|| {
            let snapshot = self.build_snapshot();
            self.inner.snapshot_tx.send_if_modified(|current| {
                if *current != snapshot {
                    *current = snapshot;
                    true
                } else {
                    false
                }
            });
        });
    }

    fn build_snapshot(&self) -> WslSnapshot {
        let supported = self.is_supported();
        let state = self
            .inner
            .state
            .lock()
            .expect("WSL service state lock is not poisoned");
        if !supported {
            return WslSnapshot {
                supported: false,
                channel: self.inner.channel.clone(),
                windows_version: self.inner.windows_version.to_string(),
                release_build: self.inner.release_build,
                host: WslHostState::Unsupported,
                distros: Vec::new(),
            };
        }

        let records: HashMap<String, WslDistroRecord> = self
            .inner
            .supervisor
            .records()
            .list()
            .into_iter()
            .map(|r| (r.distro.clone(), r))
            .collect();
        let active_remotes: HashMap<String, RemoteStatus> = self
            .inner
            .serving
            .redeemer()
            .list_remotes()
            .into_iter()
            .map(|r| (r.name, r.status))
            .collect();

        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let release_tag = format!("v{}", self.inner.windows_version);
        let release_url = shaman_release_manifest::release_url(&release_tag);

        let build_update_info = |meta: Option<&DistroMeta>,
                                 remote_status: Option<RemoteStatus>|
         -> WslUpdateInfo {
            let installed_version = meta.and_then(|m| m.installed_version.clone());
            let protocol_behind = meta.is_some_and(|m| m.protocol_behind)
                || remote_status == Some(RemoteStatus::Behind);
            let version_behind = installed_version
                .as_deref()
                .and_then(|v| v.parse::<Version>().ok())
                .is_some_and(|installed| installed < self.inner.windows_version);
            let update_available = protocol_behind || version_behind;
            let manual_guidance = meta
                .and_then(|m| m.update_eligibility.as_ref())
                .and_then(|elig| guidance_for(elig, &release_url));
            WslUpdateInfo {
                update_available,
                installed_version,
                target_version: update_available.then(|| self.inner.windows_version.to_string()),
                protocol_behind,
                manual_guidance,
            }
        };

        let paired_state = |distro: &str,
                            rec: &WslDistroRecord,
                            meta: Option<&DistroMeta>,
                            remote_status: RemoteStatus|
         -> WslDistroState {
            if let Some(detail) = self.inner.supervisor.binary_missing(distro) {
                WslDistroState::Broken {
                    reason: WslBrokenReason::BinaryMissing {
                        executable: rec.linux_executable.clone(),
                        detail,
                    },
                }
            } else if let Some(detail) = self.inner.supervisor.key_mismatch(distro) {
                WslDistroState::Broken {
                    reason: WslBrokenReason::KeyMismatch { detail },
                }
            } else if let Some(broken) = meta.and_then(|m| m.broken_reason.clone()) {
                WslDistroState::Broken { reason: broken }
            } else if remote_status == RemoteStatus::Revoked {
                WslDistroState::Broken {
                    reason: WslBrokenReason::Revoked {
                        detail: "the WSL2 server revoked this pairing".to_owned(),
                    },
                }
            } else if meta.is_some_and(|m| m.wsl_server_running) {
                WslDistroState::PairedRunning
            } else {
                wake_state_to_distro_state(self.inner.supervisor.wake_state(distro))
            }
        };

        for info in &state.discovered {
            seen.insert(info.name.clone());
            let record = records.get(&info.name);
            let meta = state.meta.get(&info.name);
            let remote_status = record.and_then(|r| active_remotes.get(&r.remote_name).copied());
            let distro_state = if let Some(job) = state.jobs.get(&info.name) {
                active_job_to_distro_state(&job.kind)
            } else if !info.is_wsl2() {
                WslDistroState::UnsupportedWsl1
            } else if let (Some(rec), Some(status)) = (record, remote_status) {
                paired_state(&info.name, rec, meta, status)
            } else {
                WslDistroState::ReadyToSetup
            };

            let paired = remote_status.is_some();
            rows.push(WslDistroSnapshot {
                name: info.name.clone(),
                wsl_version: info.version,
                is_default: info.is_default,
                state: distro_state,
                remote_name: paired.then(|| record.unwrap().remote_name.clone()),
                vsock_port: paired.then(|| record.unwrap().vsock_port),
                linux_executable: record.map(|r| r.linux_executable.clone()),
                paired_back: meta.is_some_and(|m| m.paired_back),
                update: paired.then(|| build_update_info(meta, remote_status)),
                last_setup: meta.and_then(|m| m.last_setup.clone()),
                last_update: meta.and_then(|m| m.last_update.clone()),
            });
        }

        // Include configured distros that are missing from `wsl --list --verbose`
        // (unregistered/renamed distros preserve their Pairing and surface DistroMissing).
        for rec in self.inner.supervisor.records().list() {
            if seen.contains(&rec.distro) {
                continue;
            }
            let meta = state.meta.get(&rec.distro);
            let remote_status = active_remotes.get(&rec.remote_name).copied();
            let distro_state = if let Some(job) = state.jobs.get(&rec.distro) {
                active_job_to_distro_state(&job.kind)
            } else if state.has_discovered {
                WslDistroState::Broken {
                    reason: WslBrokenReason::DistroMissing,
                }
            } else if let Some(status) = remote_status {
                paired_state(&rec.distro, &rec, meta, status)
            } else {
                wake_state_to_distro_state(self.inner.supervisor.wake_state(&rec.distro))
            };
            rows.push(WslDistroSnapshot {
                name: rec.distro.clone(),
                wsl_version: 2,
                is_default: false,
                state: distro_state,
                remote_name: Some(rec.remote_name.clone()),
                vsock_port: Some(rec.vsock_port),
                linux_executable: Some(rec.linux_executable.clone()),
                paired_back: meta.is_some_and(|m| m.paired_back),
                update: Some(build_update_info(meta, remote_status)),
                last_setup: meta.and_then(|m| m.last_setup.clone()),
                last_update: meta.and_then(|m| m.last_update.clone()),
            });
        }

        WslSnapshot {
            supported: true,
            channel: self.inner.channel.clone(),
            windows_version: self.inner.windows_version.to_string(),
            release_build: self.inner.release_build,
            host: state.host_state.clone(),
            distros: rows,
        }
    }
}

async fn probe_distro_home(host: &dyn WslHost, distro: &str) -> String {
    match host
        .run_command(WslCommand::exec(
            distro,
            "sh",
            ["-c", "printf '%s' \"${HOME:-}\""],
        ))
        .await
    {
        Ok(out) if out.success() => {
            let home = decode_wsl_output(&out.stdout).trim().to_owned();
            if home.starts_with('/') {
                home
            } else {
                "/root".to_owned()
            }
        }
        _ => "/root".to_owned(),
    }
}

fn active_job_to_distro_state(kind: &ActiveJobKind) -> WslDistroState {
    match kind {
        ActiveJobKind::Setup(phase) => WslDistroState::SettingUp {
            phase: phase.clone(),
        },
        ActiveJobKind::Updating { phase, detail } => WslDistroState::Updating {
            phase: phase.clone(),
            detail: detail.clone(),
        },
    }
}

fn wake_state_to_distro_state(wake_state: Option<WslWakeState>) -> WslDistroState {
    match wake_state {
        Some(WslWakeState::Running | WslWakeState::Starting) => WslDistroState::PairedRunning,
        Some(WslWakeState::ExternallyStopped) => WslDistroState::PairedStopped {
            reason: WslStoppedKind::ExternallyStopped,
        },
        Some(WslWakeState::ManuallyStopped) => WslDistroState::PairedStopped {
            reason: WslStoppedKind::ManuallyStopped,
        },
        Some(WslWakeState::Missing) => WslDistroState::Broken {
            reason: WslBrokenReason::DistroMissing,
        },
        Some(WslWakeState::Dormant) | None => WslDistroState::PairedStopped {
            reason: WslStoppedKind::Dormant,
        },
    }
}

/// Drop guard ensuring a newly spawned keepalive anchor is terminated if the
/// setup task is aborted or returns before `attach_running_distro` takes ownership.
struct UncommittedAnchorGuard {
    anchor: Option<crate::wsl::host::SpawnedWslAnchor>,
}

impl UncommittedAnchorGuard {
    fn new(anchor: crate::wsl::host::SpawnedWslAnchor) -> Self {
        Self {
            anchor: Some(anchor),
        }
    }

    fn take(&mut self) -> crate::wsl::host::SpawnedWslAnchor {
        self.anchor.take().expect("uncommitted anchor still held")
    }

    async fn kill_now(&mut self) {
        if let Some(anchor) = self.anchor.take() {
            anchor.handle.kill().await;
        }
    }
}

impl Drop for UncommittedAnchorGuard {
    fn drop(&mut self) {
        if let Some(anchor) = self.anchor.take() {
            let handle = anchor.handle;
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    handle.kill().await;
                });
            }
        }
    }
}

struct JobFailure {
    phase: String,
    message: String,
    manual_guidance: Option<ManualGuidance>,
    identity_problem: Option<IdentityKeyProblem>,
}

enum JobAbort {
    Cancelled,
    Failed(Box<JobFailure>),
}

impl JobAbort {
    fn failed(phase: &str, message: impl Into<String>) -> Self {
        Self::Failed(Box::new(JobFailure {
            phase: phase.to_owned(),
            message: message.into(),
            manual_guidance: None,
            identity_problem: None,
        }))
    }

    fn failed_with_identity(
        phase: &str,
        message: impl Into<String>,
        identity_problem: Option<IdentityKeyProblem>,
    ) -> Self {
        Self::Failed(Box::new(JobFailure {
            phase: phase.to_owned(),
            message: message.into(),
            manual_guidance: None,
            identity_problem,
        }))
    }

    fn from_delivery(err: DeliveryError) -> Self {
        Self::Failed(Box::new(JobFailure {
            phase: err.phase.to_owned(),
            message: err.message,
            manual_guidance: err.manual_guidance,
            identity_problem: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{HardwareProbeStatus, IdentityBlastRadius};

    fn base_identity_status() -> IdentityStatus {
        IdentityStatus {
            backing: IdentityBacking::None,
            allow_software: None,
            dismissed_software_notice_fingerprint: None,
            blast_radius: IdentityBlastRadius::default(),
            shaman_identity_store_override: None,
            hardware_probe: None,
            release_build: true,
            strongest_software_tier: None,
            record: None,
            upgrade_offer: None,
            software_consent: None,
            pq_probe: None,
        }
    }

    #[test]
    fn identity_preflight_skips_prompts_for_debug_keyed_tpm_and_opted_in() {
        // Debug build -> Proceed
        let mut debug = base_identity_status();
        debug.release_build = false;
        assert_eq!(
            classify_identity_status(&debug, None, WslIdentityConsentTarget::WslDistro, "Ubuntu"),
            IdentityPreflightAction::Proceed
        );

        // Already keyed -> Proceed
        let mut keyed = base_identity_status();
        keyed.backing = IdentityBacking::Software {
            tier: SoftwareFallbackTier::File,
            fingerprint: "fp".to_owned(),
            hardware_available: false,
            notice_dismissed: false,
        };
        assert_eq!(
            classify_identity_status(&keyed, None, WslIdentityConsentTarget::WslDistro, "Ubuntu"),
            IdentityPreflightAction::Proceed
        );

        // TPM available -> Proceed
        let mut tpm = base_identity_status();
        tpm.hardware_probe = Some(HardwareProbeStatus {
            backend: "TPM 2.0".to_owned(),
            outcome: HardwareProbeOutcome::Available,
            cause: None,
            remediation: None,
        });
        assert_eq!(
            classify_identity_status(&tpm, None, WslIdentityConsentTarget::WslDistro, "Ubuntu"),
            IdentityPreflightAction::Proceed
        );

        // Already opted in to file -> Proceed
        let mut opted_file = base_identity_status();
        opted_file.allow_software = Some(SoftwareFallbackTier::File);
        opted_file.strongest_software_tier = Some(SoftwareFallbackTier::File);
        assert_eq!(
            classify_identity_status(
                &opted_file,
                None,
                WslIdentityConsentTarget::WslDistro,
                "Ubuntu"
            ),
            IdentityPreflightAction::Proceed
        );
    }

    #[test]
    fn identity_preflight_handles_fallback_tpm_permission_store_refused_and_existing_key_errors() {
        // Standard FallbackEligible in WSL2
        let mut fallback = base_identity_status();
        fallback.hardware_probe = Some(HardwareProbeStatus {
            backend: "TPM 2.0".to_owned(),
            outcome: HardwareProbeOutcome::Unavailable,
            cause: Some("no TPM 2.0 is available here".to_owned()),
            remediation: Some("WSL2 does not expose a TPM to Linux distros.".to_owned()),
        });
        fallback.strongest_software_tier = Some(SoftwareFallbackTier::File);
        match classify_identity_status(
            &fallback,
            None,
            WslIdentityConsentTarget::WslDistro,
            "Ubuntu",
        ) {
            IdentityPreflightAction::NeedsConsent(prompt) => {
                assert_eq!(prompt.target, WslIdentityConsentTarget::WslDistro);
                assert_eq!(prompt.kind, WslIdentityConsentKind::FallbackEligible);
                assert_eq!(prompt.tier, SoftwareFallbackTier::File);
            }
            other => panic!("expected FallbackEligible consent, got {other:?}"),
        }

        // LinuxTpmPermissionDenied (FixableBlock + strongest_software_tier set)
        let mut tpm_perm = base_identity_status();
        tpm_perm.hardware_probe = Some(HardwareProbeStatus {
            backend: "TPM 2.0".to_owned(),
            outcome: HardwareProbeOutcome::FixableBlock,
            cause: Some("this user may not use the TPM at /dev/tpmrm0".to_owned()),
            remediation: Some("Run `sudo usermod -aG tss \"$USER\"`".to_owned()),
        });
        tpm_perm.strongest_software_tier = Some(SoftwareFallbackTier::System);
        match classify_identity_status(
            &tpm_perm,
            None,
            WslIdentityConsentTarget::WslDistro,
            "Ubuntu",
        ) {
            IdentityPreflightAction::NeedsConsent(prompt) => {
                assert_eq!(
                    prompt.kind,
                    WslIdentityConsentKind::LinuxTpmPermissionDenied
                );
                assert_eq!(prompt.tier, SoftwareFallbackTier::System);
                assert!(prompt.remediation.as_deref().unwrap().contains("tss"));
            }
            other => panic!("expected LinuxTpmPermissionDenied consent, got {other:?}"),
        }

        // store_refused_fallback (`allow_software: system`, strongest_software_tier dropped to `file`)
        let mut store_refused = base_identity_status();
        store_refused.allow_software = Some(SoftwareFallbackTier::System);
        store_refused.strongest_software_tier = Some(SoftwareFallbackTier::File);
        match classify_identity_status(
            &store_refused,
            None,
            WslIdentityConsentTarget::WslDistro,
            "Ubuntu",
        ) {
            IdentityPreflightAction::NeedsConsent(prompt) => {
                assert_eq!(prompt.kind, WslIdentityConsentKind::StoreRefusedFallback);
                assert_eq!(prompt.tier, SoftwareFallbackTier::File);
            }
            other => panic!("expected StoreRefusedFallback consent, got {other:?}"),
        }

        // Non-fallback-eligible FixableBlock (e.g. TPM lockout) -> Fail RemediationOnly
        let mut lockout = base_identity_status();
        lockout.hardware_probe = Some(HardwareProbeStatus {
            backend: "TPM 2.0".to_owned(),
            outcome: HardwareProbeOutcome::FixableBlock,
            cause: Some("the TPM has locked itself out".to_owned()),
            remediation: Some("Clear the lockout in tpm.msc.".to_owned()),
        });
        match classify_identity_status(
            &lockout,
            None,
            WslIdentityConsentTarget::WindowsHost,
            "Ubuntu",
        ) {
            IdentityPreflightAction::Fail { problem, .. } => {
                assert_eq!(
                    problem.disposition,
                    IdentityProblemDisposition::RemediationOnly
                );
            }
            other => panic!("expected RemediationOnly fail, got {other:?}"),
        }

        // ConfirmedPermanentLoss on standing -> non-destructive Fail
        let perm_loss = IdentityKeyProblem {
            disposition: IdentityProblemDisposition::ConfirmedPermanentLoss,
            hardware_backend: Some("TPM 2.0".to_owned()),
            cause: "the TPM key was cleared".to_owned(),
            remediation: "Run `shaman server identity reset --yes`.".to_owned(),
            blast_radius: Some(IdentityBlastRadius {
                peers: 2,
                remotes: 1,
                relay_logins: 0,
            }),
        };
        match classify_identity_status(
            &base_identity_status(),
            Some(&perm_loss),
            WslIdentityConsentTarget::WindowsHost,
            "Ubuntu",
        ) {
            IdentityPreflightAction::Fail { problem, .. } => {
                assert_eq!(
                    problem.disposition,
                    IdentityProblemDisposition::ConfirmedPermanentLoss
                );
            }
            other => panic!("expected ConfirmedPermanentLoss fail, got {other:?}"),
        }
    }

    #[test]
    fn choose_windows_remote_name_handles_defaults_collisions_and_everywhere() {
        let empty = HashSet::new();
        assert_eq!(
            choose_windows_remote_name("Ubuntu-24.04", None, &empty).unwrap(),
            "Ubuntu-24.04"
        );
        // Reserved name `everywhere` is suffixed automatically.
        assert_eq!(
            choose_windows_remote_name("everywhere", None, &empty).unwrap(),
            "everywhere-2"
        );
        // Collision suffixes `-2`, `-3`.
        let existing = HashSet::from(["Ubuntu-24.04".to_owned(), "Ubuntu-24.04-2".to_owned()]);
        assert_eq!(
            choose_windows_remote_name("Ubuntu-24.04", None, &existing).unwrap(),
            "Ubuntu-24.04-3"
        );
        // Explicit colliding or reserved name fails cleanly.
        assert!(choose_windows_remote_name("Ubuntu-24.04", Some("everywhere"), &empty).is_err());
        assert!(
            choose_windows_remote_name("Ubuntu-24.04", Some("Ubuntu-24.04"), &existing).is_err()
        );
    }

    #[test]
    fn parse_delegated_update_output_maps_all_cli_outcomes() {
        let updated = br#"{"action":"apply","outcome":"updated","current_version":"0.3.0","target_version":"0.4.0"}"#;
        assert_eq!(
            parse_delegated_update_output(updated, b"", Some(0)),
            WslUpdateOutcome::Updated {
                from_version: Some("0.3.0".to_owned()),
                to_version: Some("0.4.0".to_owned()),
            }
        );

        let manual = br#"{"action":"apply","outcome":"manual_only","manual_guidance":{"reason":"externally_managed","message":"Installed via Nix.","suggested_command":null,"release_url":"https://example.com"}}"#;
        match parse_delegated_update_output(manual, b"", Some(2)) {
            WslUpdateOutcome::ManualOnly { guidance } => {
                assert_eq!(guidance.reason, ManualReason::ExternallyManaged);
                assert_eq!(guidance.message, "Installed via Nix.");
            }
            other => panic!("expected ManualOnly, got {other:?}"),
        }

        let rolled_back = br#"{"action":"apply","outcome":"rolled_back","error":"new server failed health check"}"#;
        assert_eq!(
            parse_delegated_update_output(rolled_back, b"", Some(1)),
            WslUpdateOutcome::RolledBack {
                message: "new server failed health check".to_owned()
            }
        );
    }

    mod live_identity_consent {
        use std::{
            path::PathBuf,
            sync::{Arc, Mutex},
            time::Duration,
        };

        use shaman_managed_client::{ManagedClient, ManagedClientConfig};
        use shaman_pairing::{VmId, wsl::testing::VirtualWslBus};
        use tokio::time::{Instant, timeout};

        use super::*;
        use crate::{
            protocol::{
                HardwareProbeOutcome, HardwareProbeStatus, IdentityStatus, SoftwareFallbackTier,
                update::UpdateEligibility,
                wsl::{
                    WslDistroState, WslIdentityConsentDecision, WslIdentityConsentKind,
                    WslIdentityConsentTarget, WslSetupOutcome, WslSetupPhase, WslSetupRequest,
                },
            },
            secret_store::NoSecretStore,
            server::{ServerConfig, ServerTimings},
            serving::{IdentityKeeping, Selection, SoftwareOnlyIdentityBackend},
            wsl::{
                host::{SpawnedWslAnchor, WslCommandOutput, WslHostError, WslHostStatus},
                parse::{WslDistroInfo, WslDistroRunState},
            },
            wsl_helpers::{BUILD_INFO_COMMAND, BuildInfo, WSL_ENABLE_SERVING_COMMAND},
        };

        struct IdentityTestHost {
            wsl_identity_status: Mutex<Result<IdentityStatus, String>>,
            commands: Mutex<Vec<Vec<String>>>,
        }

        impl IdentityTestHost {
            fn new(status: Result<IdentityStatus, String>) -> Arc<Self> {
                Arc::new(Self {
                    wsl_identity_status: Mutex::new(status),
                    commands: Mutex::new(Vec::new()),
                })
            }
        }

        #[async_trait::async_trait]
        impl WslHost for IdentityTestHost {
            fn is_supported(&self) -> bool {
                true
            }

            async fn host_status(&self) -> WslHostStatus {
                WslHostStatus::Ready {
                    wsl_version: Some("2.4.11.0".to_owned()),
                }
            }

            async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
                Ok(vec![WslDistroInfo {
                    name: "Ubuntu-24.04".to_owned(),
                    state: WslDistroRunState::Running,
                    version: 2,
                    is_default: true,
                }])
            }

            async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
                Ok(vec!["Ubuntu-24.04".to_owned()])
            }

            async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
                Ok(VmId(uuid::Uuid::from_bytes([7; 16])))
            }

            async fn run_command(
                &self,
                command: WslCommand,
            ) -> Result<WslCommandOutput, WslHostError> {
                let mut recorded = vec![command.program.clone()];
                recorded.extend(command.args.clone());
                self.commands.lock().unwrap().push(recorded);

                if command.program == "sh" && command.args.first().map(String::as_str) == Some("-c")
                {
                    let script = command.args.get(1).map(String::as_str).unwrap_or("");
                    if script.contains("GNU_LIBC_VERSION") {
                        return Ok(WslCommandOutput {
                            exit_code: Some(0),
                            stdout: b"ARCH=x86_64\nGETCONF=glibc 2.39\nLDD=ldd 2.39\nHOME=/home/alice\nXDG_DATA_HOME=\n".to_vec(),
                            stderr: Vec::new(),
                        });
                    }
                    if script == "test -x \"$1\"" {
                        let target = command.args.get(3).map(String::as_str).unwrap_or("");
                        let ok = target == "/home/alice/.local/bin/shaman";
                        return Ok(WslCommandOutput {
                            exit_code: Some(if ok { 0 } else { 1 }),
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        });
                    }
                }
                if command.program == "sh"
                    && command.args.first().map(String::as_str) == Some("-lc")
                {
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                if command.args.first().map(String::as_str) == Some(BUILD_INFO_COMMAND) {
                    let info = BuildInfo {
                        version: "0.5.0".to_owned(),
                        protocol_version: crate::protocol::PROTOCOL_VERSION,
                        protocol_floor: crate::protocol::PROTOCOL_FLOOR,
                        build_identity: "test".to_owned(),
                        release_track: Some("stable".to_owned()),
                        wsl_vsock: true,
                        canonical_exe: PathBuf::from("/home/alice/.local/bin/shaman"),
                        update_eligibility: UpdateEligibility::Eligible,
                    };
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: serde_json::to_vec(&info).unwrap(),
                        stderr: Vec::new(),
                    });
                }
                if command.args == ["server", "identity", "status", "--json", "--probe"] {
                    return match self.wsl_identity_status.lock().unwrap().clone() {
                        Ok(status) => Ok(WslCommandOutput {
                            exit_code: Some(0),
                            stdout: serde_json::to_vec(&status).unwrap(),
                            stderr: Vec::new(),
                        }),
                        Err(err) => Ok(WslCommandOutput {
                            exit_code: Some(1),
                            stdout: Vec::new(),
                            stderr: err.into_bytes(),
                        }),
                    };
                }
                if command.args.len() == 4
                    && command.args[0..3] == ["server", "identity", "allow-software"]
                {
                    let tier = if command.args[3] == "system" {
                        SoftwareFallbackTier::System
                    } else {
                        SoftwareFallbackTier::File
                    };
                    if let Ok(ref mut status) = *self.wsl_identity_status.lock().unwrap() {
                        status.allow_software = Some(tier);
                    }
                    return Ok(WslCommandOutput {
                        exit_code: Some(0),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                if command.args == [WSL_ENABLE_SERVING_COMMAND] {
                    // Stop cleanly right after identity consent passes so we can
                    // inspect every identity-consent mutation without needing a second server.
                    return Ok(WslCommandOutput {
                        exit_code: Some(1),
                        stdout: Vec::new(),
                        stderr: b"reached starting_server after consent".to_vec(),
                    });
                }
                Ok(WslCommandOutput {
                    exit_code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"unexpected".to_vec(),
                })
            }

            async fn spawn_anchor(
                &self,
                _distro: &str,
                _linux_executable: &str,
                _channel: &str,
            ) -> Result<SpawnedWslAnchor, WslHostError> {
                Err(WslHostError::CommandFailed("not reached".to_owned()))
            }
        }

        fn tpm_less_release_keeping() -> IdentityKeeping {
            let store: Arc<dyn crate::secret_store::SecretStore> = Arc::new(NoSecretStore);
            IdentityKeeping {
                backend: Arc::new(SoftwareOnlyIdentityBackend::new(store.clone())),
                store,
                selection: Selection::ReleaseBuild,
                strategy: None,
                channel: "release".to_owned(),
            }
        }

        async fn spawn_windows_test_server(
            host: Arc<dyn WslHost>,
            windows_tpm_less_release: bool,
        ) -> (
            crate::server::RunningServer,
            ManagedClient,
            tempfile::TempDir,
            tempfile::TempDir,
            tempfile::TempDir,
        ) {
            let state_dir = tempfile::tempdir().unwrap();
            let data_dir = tempfile::tempdir().unwrap();
            let config_dir = tempfile::tempdir().unwrap();
            let bus = VirtualWslBus::new(VmId(uuid::Uuid::from_bytes([7; 16])));
            let mut timings = ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            }
            .with_wsl_transport(bus.windows_transport())
            .with_wsl_host(host);
            if windows_tpm_less_release {
                timings = timings.with_test_identity(tpm_less_release_keeping(), true);
            }
            let config = ServerConfig::new(state_dir.path(), "release")
                .unwrap()
                .with_data_dir(data_dir.path())
                .with_config_dir(config_dir.path());
            let server = crate::server::spawn_with_timings(config, timings)
                .await
                .unwrap();
            let client = ManagedClient::connect(
                ManagedClientConfig::new(state_dir.path(), "release")
                    .unwrap()
                    .with_recovery_backoff(Duration::from_millis(15), Duration::from_millis(30)),
            )
            .await
            .unwrap();
            (server, client, state_dir, data_dir, config_dir)
        }

        async fn wait_for_snapshot(
            client: &ManagedClient,
            predicate: impl Fn(&WslSnapshot) -> bool,
        ) -> WslSnapshot {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snap = client.administration().wsl_status(false).await.unwrap();
                if predicate(&snap) {
                    return snap;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for WSL snapshot; latest: {snap:?}"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }

        #[tokio::test]
        async fn separate_wsl2_and_windows_consent_steps_and_wrong_target_rejection() {
            let mut wsl_status = base_identity_status();
            wsl_status.hardware_probe = Some(HardwareProbeStatus {
                backend: "TPM 2.0".to_owned(),
                outcome: HardwareProbeOutcome::Unavailable,
                cause: Some("no TPM 2.0 is available here".to_owned()),
                remediation: Some("WSL2 does not expose a TPM to Linux distros.".to_owned()),
            });
            wsl_status.strongest_software_tier = Some(SoftwareFallbackTier::File);

            let host = IdentityTestHost::new(Ok(wsl_status));
            let (server, client, _s, _d, _c) = spawn_windows_test_server(host.clone(), true).await;

            let started = client
                .administration()
                .wsl_start_setup(WslSetupRequest {
                    distro: Some("Ubuntu-24.04".to_owned()),
                    ..WslSetupRequest::default()
                })
                .await
                .unwrap();
            assert!(!started.attached);

            // Step 1: Must pause for WSL2 distro consent first.
            let snap = wait_for_snapshot(&client, |s| {
                matches!(
                    s.distro("Ubuntu-24.04").map(|d| &d.state),
                    Some(WslDistroState::SettingUp {
                        phase: WslSetupPhase::AwaitingIdentityConsent { prompt }
                    }) if prompt.target == WslIdentityConsentTarget::WslDistro
                )
            })
            .await;
            let Some(WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent { prompt },
            }) = snap.distro("Ubuntu-24.04").map(|d| &d.state)
            else {
                unreachable!()
            };
            assert_eq!(prompt.kind, WslIdentityConsentKind::FallbackEligible);
            assert_eq!(prompt.tier, SoftwareFallbackTier::File);

            // Submitting WindowsHost target while WSL2 prompt is pending must fail!
            assert!(
                client
                    .administration()
                    .wsl_submit_identity_consent(
                        "Ubuntu-24.04",
                        WslIdentityConsentDecision {
                            target: WslIdentityConsentTarget::WindowsHost,
                            allow_tier: Some(SoftwareFallbackTier::File),
                        },
                    )
                    .await
                    .is_err()
            );

            // Approve WSL2 distro consent -> must advance to a SECOND separate WindowsHost prompt!
            client
                .administration()
                .wsl_submit_identity_consent(
                    "Ubuntu-24.04",
                    WslIdentityConsentDecision {
                        target: WslIdentityConsentTarget::WslDistro,
                        allow_tier: Some(SoftwareFallbackTier::File),
                    },
                )
                .await
                .unwrap();

            let snap = wait_for_snapshot(&client, |s| {
                matches!(
                    s.distro("Ubuntu-24.04").map(|d| &d.state),
                    Some(WslDistroState::SettingUp {
                        phase: WslSetupPhase::AwaitingIdentityConsent { prompt }
                    }) if prompt.target == WslIdentityConsentTarget::WindowsHost
                )
            })
            .await;
            let Some(WslDistroState::SettingUp {
                phase: WslSetupPhase::AwaitingIdentityConsent { prompt },
            }) = snap.distro("Ubuntu-24.04").map(|d| &d.state)
            else {
                unreachable!()
            };
            assert_eq!(prompt.target, WslIdentityConsentTarget::WindowsHost);
            assert_eq!(prompt.tier, SoftwareFallbackTier::File);

            // Submitting WslDistro target while WindowsHost prompt is pending must fail!
            assert!(
                client
                    .administration()
                    .wsl_submit_identity_consent(
                        "Ubuntu-24.04",
                        WslIdentityConsentDecision {
                            target: WslIdentityConsentTarget::WslDistro,
                            allow_tier: Some(SoftwareFallbackTier::File),
                        },
                    )
                    .await
                    .is_err()
            );

            // Approve WindowsHost consent -> advances past identity consent to StartingServer!
            client
                .administration()
                .wsl_submit_identity_consent(
                    "Ubuntu-24.04",
                    WslIdentityConsentDecision {
                        target: WslIdentityConsentTarget::WindowsHost,
                        allow_tier: Some(SoftwareFallbackTier::File),
                    },
                )
                .await
                .unwrap();

            let settled = wait_for_snapshot(&client, |s| {
                s.distro("Ubuntu-24.04")
                    .and_then(|d| d.last_setup.as_ref())
                    .is_some()
            })
            .await;
            match settled
                .distro("Ubuntu-24.04")
                .unwrap()
                .last_setup
                .as_ref()
                .unwrap()
            {
                WslSetupOutcome::Failed { phase, message, .. } => {
                    assert_eq!(phase, "starting_server");
                    assert!(message.contains("reached starting_server after consent"));
                }
                other => panic!("expected starting_server stop marker, got {other:?}"),
            }
            // Verify Windows policy was actually persisted.
            let win_id = client
                .administration()
                .identity_status(false)
                .await
                .unwrap();
            assert_eq!(win_id.allow_software, Some(SoftwareFallbackTier::File));

            server.shutdown().await.unwrap();
        }

        #[tokio::test]
        async fn allow_wsl_software_identity_flag_applies_only_to_wsl_and_never_windows() {
            let mut wsl_status = base_identity_status();
            wsl_status.hardware_probe = Some(HardwareProbeStatus {
                backend: "TPM 2.0".to_owned(),
                outcome: HardwareProbeOutcome::Unavailable,
                cause: Some("no TPM".to_owned()),
                remediation: None,
            });
            wsl_status.strongest_software_tier = Some(SoftwareFallbackTier::File);

            let host = IdentityTestHost::new(Ok(wsl_status));
            let (server, client, _s, _d, _c) = spawn_windows_test_server(host.clone(), true).await;

            client
                .administration()
                .wsl_start_setup(WslSetupRequest {
                    distro: Some("Ubuntu-24.04".to_owned()),
                    allow_wsl_software_identity: Some(SoftwareFallbackTier::File),
                    ..WslSetupRequest::default()
                })
                .await
                .unwrap();

            // Must skip WSL2 pause and pause strictly on WindowsHost!
            let snap = wait_for_snapshot(&client, |s| {
                matches!(
                    s.distro("Ubuntu-24.04").map(|d| &d.state),
                    Some(WslDistroState::SettingUp {
                        phase: WslSetupPhase::AwaitingIdentityConsent { prompt }
                    }) if prompt.target == WslIdentityConsentTarget::WindowsHost
                )
            })
            .await;
            assert!(snap.distro("Ubuntu-24.04").is_some());
            // Windows allow_software must STILL be None before Windows consent is given!
            let win_id = client
                .administration()
                .identity_status(false)
                .await
                .unwrap();
            assert_eq!(win_id.allow_software, None);

            client
                .administration()
                .wsl_cancel_setup("Ubuntu-24.04")
                .await
                .unwrap();
            server.shutdown().await.unwrap();
        }

        #[tokio::test]
        async fn cancel_during_identity_consent_causes_zero_serving_or_pairing_mutation() {
            let mut wsl_status = base_identity_status();
            wsl_status.hardware_probe = Some(HardwareProbeStatus {
                backend: "TPM 2.0".to_owned(),
                outcome: HardwareProbeOutcome::Unavailable,
                cause: Some("no TPM".to_owned()),
                remediation: None,
            });
            wsl_status.strongest_software_tier = Some(SoftwareFallbackTier::File);

            let host = IdentityTestHost::new(Ok(wsl_status));
            let (server, client, _s, _d, _c) = spawn_windows_test_server(host.clone(), false).await;

            client
                .administration()
                .wsl_start_setup(WslSetupRequest {
                    distro: Some("Ubuntu-24.04".to_owned()),
                    ..WslSetupRequest::default()
                })
                .await
                .unwrap();

            wait_for_snapshot(&client, |s| {
                matches!(
                    s.distro("Ubuntu-24.04").map(|d| &d.state),
                    Some(WslDistroState::SettingUp {
                        phase: WslSetupPhase::AwaitingIdentityConsent { .. }
                    })
                )
            })
            .await;

            let cancelled = client
                .administration()
                .wsl_cancel_setup("Ubuntu-24.04")
                .await
                .unwrap();
            assert_eq!(
                cancelled.distro("Ubuntu-24.04").unwrap().last_setup,
                Some(WslSetupOutcome::Cancelled)
            );
            assert_eq!(
                cancelled.distro("Ubuntu-24.04").unwrap().state,
                WslDistroState::ReadyToSetup
            );
            assert!(
                client
                    .administration()
                    .list_remotes()
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(server.wsl_supervisor().records().list().is_empty());

            // Verify zero serving or allow-software mutations were sent into WSL2.
            {
                let cmds = host.commands.lock().unwrap();
                assert!(
                    !cmds
                        .iter()
                        .any(|c| c.iter().any(|a| a == WSL_ENABLE_SERVING_COMMAND))
                );
                assert!(!cmds.iter().any(|c| c.iter().any(|a| a == "allow-software")));
            }

            server.shutdown().await.unwrap();
        }

        #[tokio::test]
        async fn store_refused_fallback_never_silently_downgrades_and_existing_key_errors_are_non_destructive()
         {
            // 1. store_refused_fallback with CLI `--allow-software-identity system` fails cleanly without downgrading to file.
            let mut store_refused = base_identity_status();
            store_refused.allow_software = Some(SoftwareFallbackTier::System);
            store_refused.strongest_software_tier = Some(SoftwareFallbackTier::File);

            let host = IdentityTestHost::new(Ok(store_refused));
            let (server, client, _s, _d, _c) = spawn_windows_test_server(host.clone(), false).await;

            client
                .administration()
                .wsl_start_setup(WslSetupRequest {
                    distro: Some("Ubuntu-24.04".to_owned()),
                    allow_wsl_software_identity: Some(SoftwareFallbackTier::System),
                    ..WslSetupRequest::default()
                })
                .await
                .unwrap();

            let settled = wait_for_snapshot(&client, |s| {
                s.distro("Ubuntu-24.04")
                    .and_then(|d| d.last_setup.as_ref())
                    .is_some()
            })
            .await;
            match settled
                .distro("Ubuntu-24.04")
                .unwrap()
                .last_setup
                .as_ref()
                .unwrap()
            {
                WslSetupOutcome::Failed { message, .. } => {
                    assert!(message.contains("platform credential store"), "{message}");
                }
                other => panic!("expected Failed on system non-downgrade, got {other:?}"),
            }
            assert!(
                !host
                    .commands
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.iter().any(|a| a == "allow-software")),
                "must never silently downgrade to file"
            );
            server.shutdown().await.unwrap();

            // 2. Existing-key error fails cleanly & non-destructively (zero reset/rotate).
            let host2 = IdentityTestHost::new(Err(
                "identity key was permanently lost in hardware; reset required".to_owned(),
            ));
            let (server2, client2, _s2, _d2, _c2) =
                spawn_windows_test_server(host2.clone(), false).await;
            client2
                .administration()
                .wsl_start_setup(WslSetupRequest {
                    distro: Some("Ubuntu-24.04".to_owned()),
                    ..WslSetupRequest::default()
                })
                .await
                .unwrap();
            let settled2 = timeout(
                Duration::from_secs(5),
                wait_for_snapshot(&client2, |s| {
                    s.distro("Ubuntu-24.04")
                        .and_then(|d| d.last_setup.as_ref())
                        .is_some()
                }),
            )
            .await
            .unwrap();
            match settled2
                .distro("Ubuntu-24.04")
                .unwrap()
                .last_setup
                .as_ref()
                .unwrap()
            {
                WslSetupOutcome::Failed {
                    identity_problem: Some(problem),
                    ..
                } => {
                    assert_eq!(
                        problem.disposition,
                        IdentityProblemDisposition::ConfirmedPermanentLoss
                    );
                }
                other => panic!("expected Failed with identity_problem, got {other:?}"),
            }
            {
                let cmds2 = host2.commands.lock().unwrap();
                assert!(
                    !cmds2
                        .iter()
                        .any(|c| c.iter().any(|a| a == "reset" || a == "rotate"))
                );
            }
            server2.shutdown().await.unwrap();
        }
    }
}
