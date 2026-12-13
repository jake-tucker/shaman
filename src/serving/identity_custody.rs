//! Post-quantum server identity custody engine: lazy capability probing with
//! bounded 10-second budget and 2s/8s progress, typed `prepare` / `verify` /
//! `install` / `load` / `invalidate` lifecycle, atomic persistence with orphan
//! cleanup, fresh local challenge verification, whole-pin checks, and
//! client-facing status, remediation, and recovery states (ADR-0115, ADR-0116,
//! Spec #1130).
//!
//! Native platform implementations (#1134 Apple, #1135 Windows, #1136 Linux)
//! plug into [`IdentityBackend`]. Live trust teardown and cutover live in
//! #1140 and #1146.
//!
//! Staged behind internal interfaces until cutover (#1146).

#![cfg_attr(not(test), allow(dead_code))]

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use ring::rand::{SecureRandom, SystemRandom};
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityAlgorithm, IdentityKind, IdentitySigner,
    IdentityStrategy, InvalidationListener, ML_DSA_SEED_LEN, PendingSignature, ScheduledSigner,
    SelfCheckError, SignContext, SignError, SignMetricsSnapshot, Signer, SigningSchedulerConfig,
    SoftwareMlDsa87Signer, current_sign_context,
};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{
    identity_marker::{
        IdentityMarker, MarkerReadError, StorageReference, UNKNOWN_IDENTITY_MESSAGE,
        ValidatedMarker,
    },
    identity_policy::{IdentityKindTag, PqIdentityPolicy, SoftwareFallbackTier},
    identity_selection::{
        CapabilityProbeResult, CustodyBlockCause, IdentityControls, InteractionMode,
        PlatformStorageNames, ProbeTarget, ProbedCapabilities, SelectedTarget, SelectionDecision,
        SoftwareStoreControl, StrategyControl, evaluate_selection, software_risk_explanation,
    },
};
use crate::{
    runtime::{protect_current_user_file, replace_private_file},
    secret_store::ItemId,
};

/// File name of the atomic identity marker in `data_dir`.
pub(crate) const IDENTITY_MARKER_FILE: &str = "server-identity.json";

/// Total wall-clock budget for a complete first-use capability probe (Spec #1130).
pub(crate) const PROBE_TOTAL_BUDGET: Duration = Duration::from_secs(10);

/// Elapsed threshold at which probing acknowledges the wait (Spec #1130).
pub(crate) const PROBE_SLOW_NOTICE_AT: Duration = Duration::from_secs(2);

/// Elapsed threshold at which probing explains nothing has changed and Esc cancels (Spec #1130).
pub(crate) const PROBE_LONG_WAIT_NOTICE_AT: Duration = Duration::from_secs(8);

/// Domain prefix prepended to 32 random bytes for every fresh local challenge.
const LOCAL_CHALLENGE_PREFIX: &[u8] = b"shaman-identity-local-check-v1\0";

/// Injectable atomic owner-only file writer matching [`replace_private_file`].
pub(crate) type AtomicFileWriter = Arc<dyn Fn(&Path, &[u8]) -> Result<()> + Send + Sync>;

/// Injectable monotonic clock so probe budgets and progress thresholds run
/// deterministically in tests without real sleeps.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Duration;
}

/// Monotonic wall-clock backed by [`Instant`].
pub(crate) struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Source of fresh random local challenge bytes for probe, creation, and load
/// self-checks (ADR-0116, #1118).
pub(crate) trait ChallengeSource: Send + Sync {
    fn next_challenge(&self) -> Result<Vec<u8>>;
}

/// Production local challenge source backed by the OS CSPRNG.
#[derive(Default)]
pub(crate) struct OsChallengeSource;

impl ChallengeSource for OsChallengeSource {
    fn next_challenge(&self) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 32];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("OS cryptographic random source failed"))?;
        let mut challenge = Vec::with_capacity(LOCAL_CHALLENGE_PREFIX.len() + nonce.len());
        challenge.extend_from_slice(LOCAL_CHALLENGE_PREFIX);
        challenge.extend_from_slice(&nonce);
        Ok(challenge)
    }
}

/// Cooperative cancellation token for lazy capability probes.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProbeCancellation(Arc<AtomicBool>);

impl ProbeCancellation {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Wait milestone reached during probing (0–2s, 2–8s, >= 8s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeWaitStage {
    Normal,
    SlowWait,
    ExtendedWait,
}

impl ProbeWaitStage {
    pub(crate) fn for_elapsed(elapsed: Duration) -> Self {
        if elapsed >= PROBE_LONG_WAIT_NOTICE_AT {
            Self::ExtendedWait
        } else if elapsed >= PROBE_SLOW_NOTICE_AT {
            Self::SlowWait
        } else {
            Self::Normal
        }
    }

    pub(crate) const fn notice(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::SlowWait => Some("Still checking this machine's hardware and key stores..."),
            Self::ExtendedWait => Some(
                "This is taking longer than expected. Nothing has been created or changed; press \
                 Esc to cancel.",
            ),
        }
    }
}

/// Status of one checklist row during probing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeCheckStatus {
    Pending,
    InProgress,
    Supported,
    Unsupported,
    Blocked,
    TimedOut,
    Cancelled,
}

/// One line in the client-facing probe checklist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProbeCheckItem {
    pub(crate) target: ProbeTarget,
    pub(crate) label: &'static str,
    pub(crate) status: ProbeCheckStatus,
    pub(crate) detail: Option<String>,
}

/// Progress snapshot delivered to clients during a lazy capability probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProbeProgress {
    pub(crate) elapsed: Duration,
    pub(crate) wait_stage: ProbeWaitStage,
    pub(crate) wait_notice: Option<&'static str>,
    pub(crate) checklist: Vec<ProbeCheckItem>,
    pub(crate) finished: bool,
    pub(crate) folded_summary: Option<String>,
}

/// Complete report produced by [`IdentityCustody::probe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProbeReport {
    pub(crate) capabilities: ProbedCapabilities,
    pub(crate) elapsed: Duration,
    pub(crate) wait_stage: ProbeWaitStage,
    pub(crate) timed_out: bool,
    pub(crate) cancelled: bool,
    pub(crate) checklist: Vec<ProbeCheckItem>,
    pub(crate) folded_summary: String,
}

impl ProbeReport {
    /// Evaluates first-use selection against `controls` and `policy`.
    pub(crate) fn evaluate(
        &self,
        controls: &IdentityControls,
        policy: &PqIdentityPolicy,
    ) -> SelectionDecision {
        evaluate_selection(controls, &self.capabilities, policy)
    }
}

/// Outcome of [`IdentityCustody::probe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProbeOutcome {
    Completed(ProbeReport),
    Cancelled {
        report: ProbeReport,
        explanation: &'static str,
    },
}

/// Target passed to [`IdentityBackend::create`] for non-file storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BackendCreateTarget {
    HardwareMlDsa87,
    HardwareMlDsa65,
    Hybrid,
    SoftwareSystem,
}

/// Newly created backend-managed key material returned before marker persistence.
pub(crate) struct BackendCreatedKey {
    pub(crate) storage: StorageReference,
    pub(crate) signer: IdentitySigner,
}

/// Why a permanent identity loss occurred (unlocks guarded recovery).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PermanentLossCause {
    /// Hardware chip permanently refused the key (foreign chip, cleared TPM, integrity failure).
    HardwareRefusal,
    /// Platform confirmed the key was permanently erased.
    KeyErased,
    /// Stored key material, blob, or Apple envelope is corrupt.
    CorruptMaterial,
    /// Opened key or Apple envelope algorithm does not match `server-identity.json`.
    AlgorithmMismatch,
    /// Opened key's whole 32-byte fingerprint does not match `server-identity.json`.
    FingerprintMismatch,
    /// Marker references another platform's hardware or store.
    PlatformMismatch,
    /// A component failed permanently during runtime signing, invalidating the whole identity.
    SigningComponentLost,
    /// `server-identity.json` is unreadable or structurally corrupt.
    UnreadableMarker,
}

impl PermanentLossCause {
    pub(crate) const fn summary(self) -> &'static str {
        match self {
            Self::HardwareRefusal => "this machine's hardware permanently refused the identity key",
            Self::KeyErased => "the identity key is permanently missing from its store",
            Self::CorruptMaterial => "the stored identity key material is corrupt",
            Self::AlgorithmMismatch => {
                "the stored key's algorithm does not match this server's identity record"
            }
            Self::FingerprintMismatch => {
                "the stored key does not match the fingerprint recorded in server-identity.json"
            }
            Self::PlatformMismatch => {
                "the identity record references hardware or storage from another platform"
            }
            Self::SigningComponentLost => {
                "an identity signing component failed permanently; the entire identity has been \
                 invalidated"
            }
            Self::UnreadableMarker => "the saved server identity record cannot be read",
        }
    }
}

/// Structured error returned by platform [`IdentityBackend`] implementations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BackendError {
    /// Confirmed permanent loss, refusal, corruption, or mismatch (guarded recovery).
    Permanent {
        cause: PermanentLossCause,
        detail: String,
    },
    /// Potentially recoverable block (locked store, missing permissions, missing device,
    /// timeout, OS downgrade losing support, unknown/ambiguous error).
    Blocked {
        cause: CustodyBlockCause,
        detail: String,
        remediation: String,
    },
    /// Confirmed lack of platform support for the requested target.
    Unsupported { detail: String },
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Permanent { detail, .. }
            | Self::Blocked { detail, .. }
            | Self::Unsupported { detail } => f.write_str(detail),
        }
    }
}

impl std::error::Error for BackendError {}

/// Status returned by [`ProbeStepContext::tick`] during an in-flight probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeStepTick {
    /// Probe may continue with `remaining` budget left in the 10-second total budget.
    Continue { remaining: Duration },
    /// Cooperative cancellation was requested; abort the probe immediately.
    Cancelled,
    /// The 10-second total probe budget has been reached; abort the probe immediately.
    TimedOut,
}

/// In-flight probe context passed to [`IdentityBackend::probe_capability`].
///
/// Allows a single slow platform call to observe cooperative cancellation,
/// enforce the shared 10-second total budget, and emit 2-second (`SlowWait`)
/// and 8-second (`ExtendedWait`) progress milestones while still running.
pub(crate) struct ProbeStepContext<'a> {
    challenge: &'a [u8],
    start: Duration,
    clock: &'a dyn Clock,
    cancel: &'a ProbeCancellation,
    checklist: &'a [ProbeCheckItem],
    last_stage: &'a mut ProbeWaitStage,
    on_progress: &'a mut dyn FnMut(ProbeProgress),
}

impl<'a> ProbeStepContext<'a> {
    /// Fresh local challenge bytes that must be signed and verified during the probe.
    pub(crate) fn challenge(&self) -> &'a [u8] {
        self.challenge
    }

    /// Remaining duration within the shared 10-second total probe budget.
    pub(crate) fn remaining_budget(&self) -> Duration {
        let elapsed = self.clock.now().saturating_sub(self.start);
        PROBE_TOTAL_BUDGET.saturating_sub(elapsed)
    }

    /// Returns whether cooperative cancellation has been requested.
    #[allow(dead_code)]
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Polls cancellation, updates elapsed wait milestones (emitting progress at
    /// 2s and 8s in-flight), and enforces the 10-second total budget.
    pub(crate) fn tick(&mut self) -> ProbeStepTick {
        if self.cancel.is_cancelled() {
            return ProbeStepTick::Cancelled;
        }
        let elapsed = self.clock.now().saturating_sub(self.start);
        let stage = ProbeWaitStage::for_elapsed(elapsed);
        if stage != *self.last_stage {
            *self.last_stage = stage;
            (self.on_progress)(ProbeProgress {
                elapsed,
                wait_stage: stage,
                wait_notice: stage.notice(),
                checklist: self.checklist.to_vec(),
                finished: false,
                folded_summary: None,
            });
        }
        if elapsed >= PROBE_TOTAL_BUDGET {
            ProbeStepTick::TimedOut
        } else {
            ProbeStepTick::Continue {
                remaining: PROBE_TOTAL_BUDGET.saturating_sub(elapsed),
            }
        }
    }
}

/// Injectable platform custody seam implemented by native slices (#1134 Apple,
/// #1135 Windows, #1136 Linux) and deterministic test fakes.
///
/// Owner-only plaintext `SoftwareFile` keys are handled directly by
/// [`IdentityCustody`] so they work identically across all platforms.
pub(crate) trait IdentityBackend: Send + Sync {
    /// Human-readable storage names for this platform.
    fn platform_names(&self) -> PlatformStorageNames;

    /// Checks whether `storage` belongs to this backend's platform.
    /// Defaults to [`StorageReference::is_native_platform`].
    fn is_supported_storage_platform(&self, storage: &StorageReference) -> bool {
        storage.is_native_platform()
    }

    /// Probes one capability using `ctx` (fresh local challenge, remaining
    /// budget, in-flight cancellation, and 2s/8s progress ticks).
    ///
    /// Implementations should use temporary keys where possible, verify the
    /// fresh local challenge (including both hybrid halves), delete any
    /// temporary key before returning, and return `ConfirmedUnsupported` ONLY
    /// on confirmed lack of support.
    fn probe_capability(
        &self,
        target: ProbeTarget,
        ctx: &mut ProbeStepContext<'_>,
    ) -> CapabilityProbeResult;

    /// Creates a new key for `target` without touching `server-identity.json`.
    fn create(
        &self,
        target: BackendCreateTarget,
        label: &str,
    ) -> Result<BackendCreatedKey, BackendError>;

    /// Opens every component of an existing identity named by `storage`.
    fn open(
        &self,
        kind: IdentityKind,
        storage: &StorageReference,
    ) -> Result<IdentitySigner, BackendError>;

    /// Best-effort deletion of external items named by `storage` (keychain
    /// items, CNG/KSP keys, Secret Service items). Called only after all open
    /// handles on the key have been dropped.
    fn delete_external(&self, storage: &StorageReference) -> Result<(), BackendError>;
}

/// Recovery disposition exposed to clients (CLI, TUI, desktop, phone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryDisposition {
    /// Confirmed permanent loss, chip refusal, corruption, or mismatch:
    /// unlocks guarded explicit recovery ("Start again with a new identity").
    ConfirmedPermanentLoss,
    /// Keychain or credential store is locked: unlock and retry.
    FixableUnlock,
    /// Temporary device loss, permissions, timeout, unknown support, or OS
    /// downgrade losing support: remediate and retry; never offer one-click reset.
    RemediationOnly,
    /// Identity uses an unrecognised format, strategy, or algorithm: update
    /// Shaman on this machine while preserving saved state.
    UnsupportedIdentity,
}

/// Client-facing problem report describing why an identity cannot be used or
/// created and what the user can do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CustodyProblem {
    pub(crate) disposition: RecoveryDisposition,
    pub(crate) cause: String,
    pub(crate) remediation: String,
    pub(crate) permanent_cause: Option<PermanentLossCause>,
    pub(crate) block_cause: Option<CustodyBlockCause>,
}

impl CustodyProblem {
    fn permanent(cause: PermanentLossCause, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        let message = if detail.is_empty() {
            cause.summary().to_owned()
        } else {
            format!("{}: {detail}", cause.summary())
        };
        Self {
            disposition: RecoveryDisposition::ConfirmedPermanentLoss,
            cause: message,
            remediation: "Start again with a new identity, ending this server's pairings and \
                          relay logins, or run `shaman server identity reset --yes`."
                .to_owned(),
            permanent_cause: Some(cause),
            block_cause: None,
        }
    }

    fn blocked(
        cause: CustodyBlockCause,
        detail: impl Into<String>,
        remediation: impl Into<String>,
    ) -> Self {
        let disposition = match cause {
            CustodyBlockCause::StoreLocked | CustodyBlockCause::HardwareAuthLocked => {
                RecoveryDisposition::FixableUnlock
            }
            _ => RecoveryDisposition::RemediationOnly,
        };
        Self {
            disposition,
            cause: detail.into(),
            remediation: remediation.into(),
            permanent_cause: None,
            block_cause: Some(cause),
        }
    }

    fn unsupported(detail: impl Into<String>) -> Self {
        Self {
            disposition: RecoveryDisposition::UnsupportedIdentity,
            cause: detail.into(),
            remediation: UNKNOWN_IDENTITY_MESSAGE.to_owned(),
            permanent_cause: None,
            block_cause: None,
        }
    }

    fn from_backend(error: BackendError) -> Self {
        match error {
            BackendError::Permanent { cause, detail } => Self::permanent(cause, detail),
            BackendError::Blocked {
                cause,
                detail,
                remediation,
            } => Self::blocked(cause, detail, remediation),
            BackendError::Unsupported { detail } => Self::blocked(
                CustodyBlockCause::OsSupportLost,
                detail,
                "Update or restore OS support for this identity's algorithm, or reset this \
                 server's identity explicitly.",
            ),
        }
    }
}

/// Persistent invalidation state raised immediately when a component fails
/// permanently during signing or via explicit [`IdentityCustody::invalidate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RuntimeInvalidation {
    pub(crate) generation: u64,
    pub(crate) fingerprint: Option<Fingerprint>,
    pub(crate) problem: CustodyProblem,
    /// Stored relationships and marker stay intact until explicit recovery.
    pub(crate) preserves_relationships: bool,
    /// Existing authenticated connections may finish while new authentication stops.
    pub(crate) allows_existing_connections_to_finish: bool,
}

/// Why [`IdentityCustody::invalidate`] was called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InvalidationReason {
    pub(crate) cause: PermanentLossCause,
    pub(crate) detail: String,
}

/// Summary of a saved identity read strictly from disk without touching hardware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredIdentitySummary {
    pub(crate) kind: IdentityKind,
    pub(crate) strategy: IdentityStrategy,
    pub(crate) algorithm: IdentityAlgorithm,
    pub(crate) fingerprint: Fingerprint,
    pub(crate) storage_location: &'static str,
    /// Actual storage followed by algorithm, e.g. `"In the Secure Enclave (ML-DSA-87)"`.
    pub(crate) summary_line: String,
    /// Persistent warning populated ONLY for software-alone identities on release builds.
    pub(crate) software_warning: Option<String>,
}

impl StoredIdentitySummary {
    fn from_validated(validated: &ValidatedMarker, warns_of_software: bool) -> Self {
        let storage_location = validated.marker.storage.display_location();
        let storage_name = validated.marker.storage.storage_name();
        let software_warning = if warns_of_software {
            validated
                .marker
                .storage
                .software_tier()
                .map(|tier| software_risk_explanation(tier, storage_name))
        } else {
            None
        };
        Self {
            kind: validated.kind,
            strategy: validated.kind.strategy(),
            algorithm: validated.kind.algorithm(),
            fingerprint: validated.fingerprint,
            storage_location,
            summary_line: validated.display_summary(),
            software_warning,
        }
    }
}

/// Saved record state reported by [`IdentityCustody::status`] without touching hardware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IdentityRecordState {
    /// No `server-identity.json` exists yet ("No identity created yet").
    Absent,
    /// A valid identity marker exists and has not been invalidated.
    Present(StoredIdentitySummary),
    /// `server-identity.json` exists but is corrupt or unreadable.
    Unreadable {
        detail: String,
        problem: CustodyProblem,
    },
    /// `server-identity.json` uses an unknown format, strategy, or algorithm.
    Unsupported {
        detail: String,
        message: &'static str,
    },
    /// A valid identity marker exists, but the loaded identity was permanently
    /// invalidated during signing and cannot be used until explicit recovery.
    Unusable {
        summary: StoredIdentitySummary,
        problem: CustodyProblem,
    },
}

/// Voluntary upgrade offer computed from the current identity, a probe report,
/// and the persisted dismissal list (ADR-0116, #1116, #1123).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UpgradeOffer {
    pub(crate) current_fingerprint: Fingerprint,
    pub(crate) current_kind: IdentityKind,
    pub(crate) best_available: IdentityKind,
    pub(crate) dismissed: bool,
    pub(crate) cost_explanation: &'static str,
}

/// Status snapshot returned by [`IdentityCustody::status`] with zero hardware access.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IdentityCustodyStatus {
    pub(crate) record: IdentityRecordState,
    pub(crate) policy: PqIdentityPolicy,
    pub(crate) generation: u64,
    pub(crate) loaded: bool,
    pub(crate) runtime_invalidation: Option<RuntimeInvalidation>,
}

impl IdentityCustodyStatus {
    /// Computes the voluntary upgrade offer for the current working identity
    /// given a completed `probe`, respecting persistent per-`(fingerprint, best_available)`
    /// dismissal.
    pub(crate) fn upgrade_offer(&self, probe: &ProbeReport) -> Option<UpgradeOffer> {
        let IdentityRecordState::Present(summary) = &self.record else {
            return None;
        };
        let best_available = probe.capabilities.strongest_available()?;
        let current_rank = IdentityKindTag::from_kind(summary.kind).strength_rank();
        let best_rank = IdentityKindTag::from_kind(best_available).strength_rank();
        if best_rank <= current_rank {
            return None;
        }
        let dismissed = self
            .policy
            .is_upgrade_dismissed(&summary.fingerprint, best_available);
        Some(UpgradeOffer {
            current_fingerprint: summary.fingerprint,
            current_kind: summary.kind,
            best_available,
            dismissed,
            cost_explanation: "Replacing this machine's identity ends existing pairings and relay \
                               logins; you will need to pair devices and log in to relays again.",
        })
    }
}

/// Request passed to [`IdentityCustody::prepare`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PrepareRequest {
    pub(crate) target: SelectedTarget,
    /// Optional software tier consent to persist when this prepared identity is installed.
    pub(crate) grants_consent: Option<SoftwareFallbackTier>,
}

/// Unverified candidate identity created by [`IdentityCustody::prepare`].
///
/// Nothing on disk or in memory has changed yet. Must pass
/// [`IdentityCustody::verify`] before [`IdentityCustody::install`].
pub(crate) struct PreparedIdentity {
    marker: IdentityMarker,
    signer: IdentitySigner,
    file_seed: Option<Zeroizing<[u8; ML_DSA_SEED_LEN]>>,
    grants_consent: Option<SoftwareFallbackTier>,
}

impl PreparedIdentity {
    pub(crate) fn fingerprint(&self) -> Fingerprint {
        self.signer.fingerprint()
    }

    pub(crate) fn kind(&self) -> IdentityKind {
        self.signer.kind()
    }

    pub(crate) fn marker(&self) -> &IdentityMarker {
        &self.marker
    }
}

/// Verified candidate identity produced ONLY by [`IdentityCustody::verify`]
/// after validating the marker, checking the whole 32-byte fingerprint, and
/// passing a fresh local challenge self-check on every component.
pub(crate) struct VerifiedIdentity {
    validated: ValidatedMarker,
    signer: IdentitySigner,
    file_seed: Option<Zeroizing<[u8; ML_DSA_SEED_LEN]>>,
    grants_consent: Option<SoftwareFallbackTier>,
}

impl VerifiedIdentity {
    pub(crate) fn fingerprint(&self) -> Fingerprint {
        self.validated.fingerprint
    }

    pub(crate) fn kind(&self) -> IdentityKind {
        self.validated.kind
    }

    pub(crate) fn marker(&self) -> &IdentityMarker {
        &self.validated.marker
    }
}

/// Whether [`IdentityCustody::install`] is creating a first identity or
/// replacing an existing one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallMode {
    /// Refuses to overwrite any existing (readable, unreadable, or unsupported) marker.
    FirstUse,
    /// Atomically replaces an existing identity marker after the caller clears local trust.
    Replace,
}

/// Result of [`IdentityCustody::install`].
#[derive(Clone)]
pub(crate) struct InstalledIdentity {
    pub(crate) loaded: LoadedIdentity,
    pub(crate) replaced_fingerprint: Option<Fingerprint>,
}

/// Active, verified identity cached in memory for one generation.
#[derive(Clone)]
pub(crate) struct LoadedIdentity {
    pub(crate) generation: u64,
    pub(crate) marker: ValidatedMarker,
    pub(crate) signer: IdentitySigner,
}

impl LoadedIdentity {
    pub(crate) fn fingerprint(&self) -> Fingerprint {
        self.marker.fingerprint
    }

    pub(crate) fn kind(&self) -> IdentityKind {
        self.marker.kind
    }

    pub(crate) fn identity(&self) -> &CanonicalIdentity {
        self.signer.identity()
    }
}

/// Typed failure returned by [`IdentityCustody`] lifecycle operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CustodyFailure {
    /// No identity has been created yet (`load` never auto-creates).
    Absent,
    /// `FirstUse` install refused because `server-identity.json` already exists.
    AlreadyExists { detail: String },
    /// Structured recovery, unlock, remediation, or unsupported-identity problem.
    Problem(CustodyProblem),
    /// Atomic persistence failed (disk full, I/O error, permission error).
    Persistence { detail: String },
}

impl fmt::Display for CustodyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("no identity created yet"),
            Self::AlreadyExists { detail } => f.write_str(detail),
            Self::Problem(problem) => write!(f, "{} {}", problem.cause, problem.remediation),
            Self::Persistence { detail } => f.write_str(detail),
        }
    }
}

impl std::error::Error for CustodyFailure {}

/// Configuration for [`IdentityCustody`].
pub(crate) struct IdentityCustodyConfig {
    pub(crate) data_dir: PathBuf,
    pub(crate) channel: String,
    pub(crate) warns_of_software: bool,
    pub(crate) backend: Arc<dyn IdentityBackend>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) challenges: Arc<dyn ChallengeSource>,
    pub(crate) write_file: AtomicFileWriter,
}

impl IdentityCustodyConfig {
    /// Constructs a production-wired configuration around `backend`.
    pub(crate) fn new(
        data_dir: PathBuf,
        channel: impl Into<String>,
        warns_of_software: bool,
        backend: Arc<dyn IdentityBackend>,
    ) -> Self {
        Self {
            data_dir,
            channel: channel.into(),
            warns_of_software,
            backend,
            clock: Arc::new(SystemClock::new()),
            challenges: Arc::new(OsChallengeSource),
            write_file: Arc::new(replace_private_file),
        }
    }
}

/// Post-quantum server identity custody manager implementing lazy probing,
/// typed `prepare` / `verify` / `install` / `load` / `invalidate`, atomic
/// storage, orphan cleanup, and runtime signing invalidation.
#[derive(Clone)]
pub(crate) struct IdentityCustody(Arc<CustodyInner>);

struct CustodyInner {
    data_dir: PathBuf,
    marker_path: PathBuf,
    key_label: String,
    warns_of_software: bool,
    backend: Arc<dyn IdentityBackend>,
    clock: Arc<dyn Clock>,
    challenges: Arc<dyn ChallengeSource>,
    write_file: AtomicFileWriter,
    /// Serializes load, install, and reset so concurrent callers never race
    /// marker writes or duplicate opens.
    op_lock: StdMutex<()>,
    held: RwLock<HeldState>,
    invalidation_tx: watch::Sender<Option<RuntimeInvalidation>>,
}

#[derive(Default)]
struct HeldState {
    generation: u64,
    loaded: Option<LoadedIdentity>,
    invalidation: Option<RuntimeInvalidation>,
}

/// Wraps an [`IdentitySigner`] so any permanent signing failure from any
/// component immediately invalidates the entire loaded identity generation,
/// while preserving bounded scheduler context, async submission, and metrics.
struct WatchedSigner {
    inner: IdentitySigner,
    generation: u64,
    custody: Weak<CustodyInner>,
}

impl WatchedSigner {
    fn new(inner: IdentitySigner, generation: u64, custody: Weak<CustodyInner>) -> Self {
        let custody_for_listener = custody.clone();
        inner.register_invalidation_listener(Arc::new(move |detail| {
            if let Some(custody_inner) = custody_for_listener.upgrade() {
                custody_inner.invalidate_generation(
                    generation,
                    InvalidationReason {
                        cause: PermanentLossCause::SigningComponentLost,
                        detail: detail.to_owned(),
                    },
                );
            }
        }));
        Self {
            inner,
            generation,
            custody,
        }
    }

    fn check_generation(&self) -> std::result::Result<Arc<CustodyInner>, SignError> {
        let Some(inner) = self.custody.upgrade() else {
            return Err(SignError::permanent("identity custody has been dropped"));
        };
        // Refuse new signatures immediately once this generation has been invalidated.
        let held = inner.read_held();
        if held.generation != self.generation || held.loaded.is_none() {
            return Err(SignError::permanent(
                "this server's loaded identity has been invalidated and can no longer sign",
            ));
        }
        drop(held);
        Ok(inner)
    }

    fn handle_error(&self, custody: &CustodyInner, err: &SignError) {
        if let SignError::Permanent(detail) = err {
            custody.invalidate_generation(
                self.generation,
                InvalidationReason {
                    cause: PermanentLossCause::SigningComponentLost,
                    detail: detail.clone(),
                },
            );
        }
    }
}

impl Signer for WatchedSigner {
    fn identity(&self) -> &CanonicalIdentity {
        self.inner.identity()
    }

    fn sign(&self, message: &[u8]) -> std::result::Result<Vec<u8>, SignError> {
        let ctx = current_sign_context().unwrap_or_else(SignContext::local);
        self.sign_with_context(message, &ctx)
    }

    fn sign_with_context(
        &self,
        message: &[u8],
        context: &SignContext,
    ) -> std::result::Result<Vec<u8>, SignError> {
        let custody = self.check_generation()?;
        self.inner
            .sign_with_context(message, context)
            .inspect_err(|err| self.handle_error(&custody, err))
    }

    fn submit_with_context(
        &self,
        message: Vec<u8>,
        context: &SignContext,
    ) -> std::result::Result<PendingSignature, SignError> {
        let custody = self.check_generation()?;
        self.inner
            .submit_with_context(message, context)
            .inspect_err(|err| self.handle_error(&custody, err))
    }

    fn signing_metrics(&self) -> Option<SignMetricsSnapshot> {
        self.inner.signing_metrics()
    }

    fn register_invalidation_listener(&self, listener: InvalidationListener) {
        self.inner.register_invalidation_listener(listener);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum MarkerWriteOutcome {
    Durable,
    InPlaceUnflushed,
}

#[derive(Debug, PartialEq, Eq)]
enum MarkerLeftAfterError {
    MatchesNew,
    NotMatching,
    Unreadable,
}

impl IdentityCustody {
    pub(crate) fn new(config: IdentityCustodyConfig) -> Self {
        let marker_path = config.data_dir.join(IDENTITY_MARKER_FILE);
        let key_label = format!(
            "Shaman server identity key ({} channel, {})",
            config.channel,
            config.data_dir.display()
        );
        Self(Arc::new(CustodyInner {
            data_dir: config.data_dir,
            marker_path,
            key_label,
            warns_of_software: config.warns_of_software,
            backend: config.backend,
            clock: config.clock,
            challenges: config.challenges,
            write_file: config.write_file,
            op_lock: StdMutex::default(),
            held: RwLock::default(),
            invalidation_tx: watch::Sender::new(None),
        }))
    }

    /// Returns the data directory holding `server-identity.json` and policy.
    pub(crate) fn data_dir(&self) -> &Path {
        &self.0.data_dir
    }

    /// Reads current identity status strictly from local disk records and
    /// in-memory state. Never probes hardware or opens external key stores.
    pub(crate) fn status(&self) -> Result<IdentityCustodyStatus> {
        let inner = &self.0;
        let (generation, loaded, runtime_invalidation) = {
            let held = inner.read_held();
            (
                held.generation,
                held.loaded.is_some(),
                held.invalidation.clone(),
            )
        };
        let policy = PqIdentityPolicy::read(&inner.data_dir)?;
        let record = match IdentityMarker::read_file(&inner.marker_path) {
            Ok(None) => IdentityRecordState::Absent,
            Ok(Some(validated)) => {
                let summary =
                    StoredIdentitySummary::from_validated(&validated, inner.warns_of_software);
                if let Some(invalidation) = &runtime_invalidation {
                    IdentityRecordState::Unusable {
                        summary,
                        problem: invalidation.problem.clone(),
                    }
                } else {
                    IdentityRecordState::Present(summary)
                }
            }
            Err(MarkerReadError::Unsupported { detail }) => IdentityRecordState::Unsupported {
                detail,
                message: UNKNOWN_IDENTITY_MESSAGE,
            },
            Err(MarkerReadError::Corrupt { detail }) => IdentityRecordState::Unreadable {
                detail: detail.clone(),
                problem: CustodyProblem::permanent(PermanentLossCause::UnreadableMarker, detail),
            },
            Err(MarkerReadError::Io { detail }) => IdentityRecordState::Unreadable {
                detail: detail.clone(),
                problem: CustodyProblem::blocked(
                    CustodyBlockCause::Transient,
                    format!("could not read saved identity record: {detail}"),
                    "Check file permissions on the Shaman data directory and try again.",
                ),
            },
        };
        Ok(IdentityCustodyStatus {
            record,
            policy,
            generation,
            loaded,
            runtime_invalidation,
        })
    }

    /// Probes only capabilities strictly stronger than `current_kind` in table
    /// order to discover voluntary upgrades without touching weaker stores.
    pub(crate) fn probe_for_upgrade(
        &self,
        current_kind: IdentityKind,
        cancel: &ProbeCancellation,
        on_progress: &mut dyn FnMut(ProbeProgress),
    ) -> ProbeOutcome {
        if current_kind == IdentityKind::HardwareMlDsa87 {
            let folded_summary =
                "Already using the strongest identity protection (hardware ML-DSA-87)".to_owned();
            on_progress(ProbeProgress {
                elapsed: Duration::ZERO,
                wait_stage: ProbeWaitStage::Normal,
                wait_notice: None,
                checklist: Vec::new(),
                finished: true,
                folded_summary: Some(folded_summary.clone()),
            });
            return ProbeOutcome::Completed(ProbeReport {
                capabilities: ProbedCapabilities {
                    platform: self.0.backend.platform_names(),
                    ..ProbedCapabilities::default()
                },
                elapsed: Duration::ZERO,
                wait_stage: ProbeWaitStage::Normal,
                timed_out: false,
                cancelled: false,
                checklist: Vec::new(),
                folded_summary,
            });
        }
        let targets: Vec<ProbeTarget> = match current_kind {
            IdentityKind::HardwareMlDsa87 => unreachable!(),
            IdentityKind::HardwareMlDsa65 => vec![ProbeTarget::HardwareMlDsa87],
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
                vec![ProbeTarget::HardwareMlDsa87, ProbeTarget::HardwareMlDsa65]
            }
            IdentityKind::SoftwareMlDsa87 => vec![
                ProbeTarget::HardwareMlDsa87,
                ProbeTarget::HardwareMlDsa65,
                ProbeTarget::Hybrid,
            ],
        };
        let controls = IdentityControls {
            build: super::identity_selection::IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        self.probe_targets(&targets, &controls, cancel, on_progress)
    }

    /// Lazily probes machine capabilities in strict table order within the
    /// 10-second budget, emitting progress milestones at 2s and 8s and honouring
    /// cancellation without mutating any saved state.
    pub(crate) fn probe(
        &self,
        controls: &IdentityControls,
        cancel: &ProbeCancellation,
        on_progress: &mut dyn FnMut(ProbeProgress),
    ) -> ProbeOutcome {
        let plan = probe_plan(controls);
        self.probe_targets(&plan, controls, cancel, on_progress)
    }

    fn probe_targets(
        &self,
        plan: &[ProbeTarget],
        controls: &IdentityControls,
        cancel: &ProbeCancellation,
        on_progress: &mut dyn FnMut(ProbeProgress),
    ) -> ProbeOutcome {
        let inner = &self.0;
        let start = inner.clock.now();
        let mut capabilities = ProbedCapabilities {
            platform: inner.backend.platform_names(),
            ..ProbedCapabilities::default()
        };

        let mut checklist: Vec<ProbeCheckItem> = plan
            .iter()
            .map(|&target| ProbeCheckItem {
                target,
                label: target.checklist_label(),
                status: ProbeCheckStatus::Pending,
                detail: None,
            })
            .collect();

        if plan.is_empty() {
            let elapsed = inner.clock.now().saturating_sub(start);
            let wait_stage = ProbeWaitStage::for_elapsed(elapsed);
            let folded_summary =
                "Using owner-only file storage (no hardware probe needed)".to_owned();
            on_progress(ProbeProgress {
                elapsed,
                wait_stage,
                wait_notice: wait_stage.notice(),
                checklist: checklist.clone(),
                finished: true,
                folded_summary: Some(folded_summary.clone()),
            });
            return ProbeOutcome::Completed(ProbeReport {
                capabilities,
                elapsed,
                wait_stage,
                timed_out: false,
                cancelled: false,
                checklist,
                folded_summary,
            });
        }

        let mut timed_out = false;
        let mut cancelled = false;

        for idx in 0..plan.len() {
            let target = plan[idx];

            if cancel.is_cancelled() {
                cancelled = true;
                for item in &mut checklist[idx..] {
                    item.status = ProbeCheckStatus::Cancelled;
                    item.detail = Some("cancelled".to_owned());
                }
                break;
            }

            let elapsed = inner.clock.now().saturating_sub(start);
            if elapsed >= PROBE_TOTAL_BUDGET {
                timed_out = true;
                let detail = "probe exceeded the 10-second total budget".to_owned();
                capabilities.set(
                    target,
                    CapabilityProbeResult::TimedOut {
                        detail: detail.clone(),
                    },
                );
                checklist[idx].status = ProbeCheckStatus::TimedOut;
                checklist[idx].detail = Some(detail);
                break;
            }

            checklist[idx].status = ProbeCheckStatus::InProgress;
            let mut last_stage = ProbeWaitStage::for_elapsed(elapsed);
            on_progress(ProbeProgress {
                elapsed,
                wait_stage: last_stage,
                wait_notice: last_stage.notice(),
                checklist: checklist.clone(),
                finished: false,
                folded_summary: None,
            });

            let challenge = match inner.challenges.next_challenge() {
                Ok(bytes) => bytes,
                Err(err) => {
                    let detail = format!("could not generate local probe challenge: {err:#}");
                    capabilities.set(
                        target,
                        CapabilityProbeResult::Blocked {
                            cause: CustodyBlockCause::Transient,
                            detail: detail.clone(),
                            remediation: "Check the operating system random source and try again."
                                .to_owned(),
                        },
                    );
                    checklist[idx].status = ProbeCheckStatus::Blocked;
                    checklist[idx].detail = Some(detail);
                    break;
                }
            };

            let raw_result = {
                let mut ctx = ProbeStepContext {
                    challenge: &challenge,
                    start,
                    clock: inner.clock.as_ref(),
                    cancel,
                    checklist: &checklist,
                    last_stage: &mut last_stage,
                    on_progress,
                };
                inner.backend.probe_capability(target, &mut ctx)
            };

            if cancel.is_cancelled() {
                cancelled = true;
                for item in &mut checklist[idx..] {
                    item.status = ProbeCheckStatus::Cancelled;
                    item.detail = Some("cancelled".to_owned());
                }
                break;
            }

            let elapsed_after = inner.clock.now().saturating_sub(start);
            let result = if matches!(raw_result, CapabilityProbeResult::TimedOut { .. })
                || elapsed_after > PROBE_TOTAL_BUDGET
            {
                timed_out = true;
                CapabilityProbeResult::TimedOut {
                    detail: "probe exceeded the 10-second total budget".to_owned(),
                }
            } else {
                raw_result
            };

            match &result {
                CapabilityProbeResult::Available { storage_label } => {
                    checklist[idx].status = ProbeCheckStatus::Supported;
                    checklist[idx].detail = Some(storage_label.clone());
                }
                CapabilityProbeResult::ConfirmedUnsupported { detail, .. } => {
                    checklist[idx].status = ProbeCheckStatus::Unsupported;
                    checklist[idx].detail = Some(detail.clone());
                }
                CapabilityProbeResult::Blocked { detail, .. } => {
                    checklist[idx].status = ProbeCheckStatus::Blocked;
                    checklist[idx].detail = Some(detail.clone());
                }
                CapabilityProbeResult::TimedOut { detail } => {
                    checklist[idx].status = ProbeCheckStatus::TimedOut;
                    checklist[idx].detail = Some(detail.clone());
                }
            }
            capabilities.set(target, result.clone());

            let stage_after = ProbeWaitStage::for_elapsed(elapsed_after);
            on_progress(ProbeProgress {
                elapsed: elapsed_after,
                wait_stage: stage_after,
                wait_notice: stage_after.notice(),
                checklist: checklist.clone(),
                finished: false,
                folded_summary: None,
            });

            if timed_out {
                break;
            }

            // Decide whether to stop early or continue descending.
            if should_stop_probing(controls, target, &result) {
                break;
            }
        }

        let elapsed = inner.clock.now().saturating_sub(start);
        let wait_stage = ProbeWaitStage::for_elapsed(elapsed);
        let folded_summary = fold_probe_summary(&checklist, cancelled, timed_out);

        on_progress(ProbeProgress {
            elapsed,
            wait_stage,
            wait_notice: wait_stage.notice(),
            checklist: checklist.clone(),
            finished: true,
            folded_summary: Some(folded_summary.clone()),
        });

        let report = ProbeReport {
            capabilities,
            elapsed,
            wait_stage,
            timed_out,
            cancelled,
            checklist,
            folded_summary,
        };

        if cancelled {
            ProbeOutcome::Cancelled {
                report,
                explanation: "Identity check cancelled; nothing was created or changed.",
            }
        } else {
            ProbeOutcome::Completed(report)
        }
    }

    /// Creates a candidate identity without touching `server-identity.json`,
    /// any existing seed file, or the currently cached identity.
    pub(crate) fn prepare(
        &self,
        request: PrepareRequest,
    ) -> std::result::Result<PreparedIdentity, CustodyFailure> {
        let inner = &self.0;
        match request.target {
            SelectedTarget::Software(SoftwareFallbackTier::File) => {
                let (software_signer, seed) = SoftwareMlDsa87Signer::generate().map_err(|err| {
                    CustodyFailure::Problem(CustodyProblem::blocked(
                        CustodyBlockCause::Transient,
                        format!("could not generate software ML-DSA-87 key: {err}"),
                        "Try again.",
                    ))
                })?;
                let signer = IdentitySigner::new(ScheduledSigner::new_software(
                    software_signer,
                    SigningSchedulerConfig::default(),
                ));
                let file_name = format!("server-identity-{}.seed", ItemId::random());
                let marker = IdentityMarker::new(
                    IdentityKind::SoftwareMlDsa87,
                    signer.fingerprint(),
                    StorageReference::SoftwareFile { file_name },
                )
                .map_err(|err| {
                    CustodyFailure::Problem(CustodyProblem::permanent(
                        PermanentLossCause::CorruptMaterial,
                        err.user_message(),
                    ))
                })?;
                Ok(PreparedIdentity {
                    marker,
                    signer,
                    file_seed: Some(seed),
                    grants_consent: request.grants_consent,
                })
            }
            target => {
                let backend_target = match target {
                    SelectedTarget::HardwareMlDsa87 => BackendCreateTarget::HardwareMlDsa87,
                    SelectedTarget::HardwareMlDsa65 => BackendCreateTarget::HardwareMlDsa65,
                    SelectedTarget::Hybrid => BackendCreateTarget::Hybrid,
                    SelectedTarget::Software(SoftwareFallbackTier::System) => {
                        BackendCreateTarget::SoftwareSystem
                    }
                    SelectedTarget::Software(SoftwareFallbackTier::File) => unreachable!(),
                };
                let created = inner
                    .backend
                    .create(backend_target, &inner.key_label)
                    .map_err(|err| CustodyFailure::Problem(CustodyProblem::from_backend(err)))?;
                let expected_kind = target.kind();
                let actual_kind = created.signer.kind();
                if actual_kind != expected_kind {
                    let storage = created.storage;
                    drop(created.signer);
                    inner.best_effort_delete_external(&storage, "mismatched prepared key");
                    return Err(CustodyFailure::Problem(CustodyProblem::permanent(
                        PermanentLossCause::AlgorithmMismatch,
                        format!(
                            "backend created {actual_kind:?} instead of requested {expected_kind:?}"
                        ),
                    )));
                }
                let marker = match IdentityMarker::new(
                    expected_kind,
                    created.signer.fingerprint(),
                    created.storage.clone(),
                ) {
                    Ok(marker) => marker,
                    Err(err) => {
                        let storage = created.storage;
                        drop(created.signer);
                        inner.best_effort_delete_external(&storage, "invalid prepared marker");
                        return Err(CustodyFailure::Problem(CustodyProblem::permanent(
                            PermanentLossCause::CorruptMaterial,
                            err.user_message(),
                        )));
                    }
                };
                Ok(PreparedIdentity {
                    marker,
                    signer: created.signer,
                    file_seed: None,
                    grants_consent: request.grants_consent,
                })
            }
        }
    }

    /// Validates a [`PreparedIdentity`]'s marker, checks its whole 32-byte
    /// fingerprint, and signs + verifies a fresh local challenge across every
    /// required component. On any failure, closes the signer handle and cleans
    /// up any external artifacts before returning the error.
    pub(crate) fn verify(
        &self,
        prepared: PreparedIdentity,
    ) -> std::result::Result<VerifiedIdentity, CustodyFailure> {
        let inner = &self.0;
        let PreparedIdentity {
            marker,
            signer,
            file_seed,
            grants_consent,
        } = prepared;

        let cleanup = |signer: IdentitySigner, storage: &StorageReference, why: &str| {
            drop(signer);
            inner.best_effort_delete_external(storage, why);
        };

        let validated = match marker.validate() {
            Ok(v) => v,
            Err(err) => {
                let storage = marker.storage.clone();
                cleanup(signer, &storage, "failed marker validation");
                return Err(CustodyFailure::Problem(CustodyProblem::permanent(
                    PermanentLossCause::CorruptMaterial,
                    err.user_message(),
                )));
            }
        };

        if signer.kind() != validated.kind {
            let storage = validated.marker.storage.clone();
            cleanup(signer, &storage, "algorithm mismatch during verification");
            return Err(CustodyFailure::Problem(CustodyProblem::permanent(
                PermanentLossCause::AlgorithmMismatch,
                "prepared key algorithm does not match marker",
            )));
        }

        if signer.fingerprint() != validated.fingerprint {
            let storage = validated.marker.storage.clone();
            cleanup(signer, &storage, "pin mismatch during verification");
            return Err(CustodyFailure::Problem(CustodyProblem::permanent(
                PermanentLossCause::FingerprintMismatch,
                "prepared key fingerprint does not match marker",
            )));
        }

        let challenge = match inner.challenges.next_challenge() {
            Ok(bytes) => bytes,
            Err(err) => {
                let storage = validated.marker.storage.clone();
                cleanup(signer, &storage, "challenge generation failed");
                return Err(CustodyFailure::Problem(CustodyProblem::blocked(
                    CustodyBlockCause::Transient,
                    format!("could not generate local verification challenge: {err:#}"),
                    "Try again.",
                )));
            }
        };

        if let Err(err) = signer.self_check(&challenge) {
            let storage = validated.marker.storage.clone();
            cleanup(signer, &storage, "failed local challenge self-check");
            return Err(CustodyFailure::Problem(problem_from_self_check(err)));
        }

        Ok(VerifiedIdentity {
            validated,
            signer,
            file_seed,
            grants_consent,
        })
    }

    /// Discards an unverified [`PreparedIdentity`], closing its handle before
    /// cleaning up any external storage artifacts.
    pub(crate) fn discard_prepared(&self, prepared: PreparedIdentity) {
        let PreparedIdentity { marker, signer, .. } = prepared;
        drop(signer);
        self.0
            .best_effort_delete_external(&marker.storage, "discarded prepared key");
    }

    /// Discards a [`VerifiedIdentity`] that will not be installed, closing its
    /// handle before cleaning up any external storage artifacts.
    pub(crate) fn discard_verified(&self, verified: VerifiedIdentity) {
        let VerifiedIdentity {
            validated, signer, ..
        } = verified;
        drop(signer);
        self.0
            .best_effort_delete_external(&validated.marker.storage, "discarded verified key");
    }

    /// Atomically persists and activates a [`VerifiedIdentity`].
    ///
    /// - Never uses a key before its marker (and seed file, if any) is durable.
    /// - `InstallMode::FirstUse` refuses to overwrite any existing readable,
    ///   unreadable, or unsupported marker.
    /// - On persistence failure before the new marker lands in place, deletes
    ///   any new seed file / external items (zero orphans) and leaves the
    ///   current identity intact.
    /// - On post-rename flush failure where the new marker IS in place, never
    ///   deletes the backing key (a marker must never outlive the key it names).
    /// - On `InstallMode::Replace`, deletes the replaced identity's old seed
    ///   file and external items best-effort AFTER the new marker is durable
    ///   and the old handle is closed.
    pub(crate) fn install(
        &self,
        verified: VerifiedIdentity,
        mode: InstallMode,
    ) -> std::result::Result<InstalledIdentity, CustodyFailure> {
        let inner = &self.0;
        let _op = inner.lock_op();

        // Guard BOTH FirstUse and Replace against an unfinished legacy migration
        // journal or an unretired unmarked legacy `server-identity.pk8` key.
        match super::legacy_migration::unretired_legacy_guard_reason(&inner.data_dir) {
            Ok(Some(reason)) => {
                self.discard_verified(verified);
                return Err(match mode {
                    InstallMode::FirstUse => CustodyFailure::AlreadyExists {
                        detail: reason.to_owned(),
                    },
                    InstallMode::Replace => CustodyFailure::Persistence {
                        detail: reason.to_owned(),
                    },
                });
            }
            Ok(None) => {}
            Err(err) => {
                self.discard_verified(verified);
                return Err(CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                });
            }
        }

        let existing_marker = IdentityMarker::read_file(&inner.marker_path);
        if mode == InstallMode::FirstUse {
            match &existing_marker {
                Ok(None) => {}
                Ok(Some(existing)) => {
                    self.discard_verified(verified);
                    return Err(CustodyFailure::AlreadyExists {
                        detail: format!(
                            "server identity {} already exists; refusing to overwrite on first use",
                            existing.fingerprint
                        ),
                    });
                }
                Err(err) => {
                    self.discard_verified(verified);
                    return Err(CustodyFailure::AlreadyExists {
                        detail: format!(
                            "an existing server identity marker is present but unreadable \
                             ({err}); refusing to mint over unreadable state"
                        ),
                    });
                }
            }
        }

        let VerifiedIdentity {
            validated,
            signer,
            file_seed,
            grants_consent,
        } = verified;

        // Step 1: Write new seed file first (unique UUID filename, so an existing seed file
        // is never overwritten in place).
        let written_seed_path = if let Some(seed) = &file_seed {
            let file_name = validated
                .marker
                .storage
                .file_name()
                .expect("file_seed only present for SoftwareFile");
            let seed_path = inner.data_dir.join(file_name);
            if let Err(err) = (inner.write_file)(&seed_path, seed.as_slice())
                .with_context(|| format!("write server identity seed {seed_path:?}"))
            {
                best_effort_remove_file(&seed_path);
                drop(signer);
                return Err(CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                });
            }
            Some(seed_path)
        } else {
            None
        };

        // Step 2: Atomically write `server-identity.json` with ADR-0096 post-failure check.
        let mut signer = Some(signer);
        let write_outcome = inner.write_new_marker(&validated.marker, || {
            // Close handle BEFORE deleting external items / new seed file.
            drop(signer.take());
            if let Some(seed_path) = &written_seed_path {
                best_effort_remove_file(seed_path);
            }
            inner.best_effort_delete_external(
                &validated.marker.storage,
                "orphaned after marker write failure",
            );
        });

        match write_outcome {
            Ok(MarkerWriteOutcome::Durable) => {}
            Ok(MarkerWriteOutcome::InPlaceUnflushed) => {
                // Marker is in place on disk, so do NOT delete backing keys; retry once for
                // durability before ever caching or using the identity.
                if let Err(err) = inner.write_marker_once(&validated.marker) {
                    // The marker on disk now names the replacement, so clear any stale cached
                    // identity to avoid split-brain between memory and disk on Replace.
                    let stale = {
                        let mut held = inner.write_held();
                        held.generation += 1;
                        held.loaded.take()
                    };
                    drop(stale);
                    return Err(CustodyFailure::Persistence {
                        detail: format!("{err:#}"),
                    });
                }
            }
            Err(err) => {
                return Err(CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                });
            }
        }

        let raw_signer = signer.expect("durable marker keeps signer alive");

        // Step 3: Activate the new generation, broadcast clear-invalidation under `write_held`,
        // and drop the old handle outside the lock.
        let (old_loaded, loaded) = {
            let mut held = inner.write_held();
            let generation = held.generation + 1;
            let watched_signer = IdentitySigner::new(WatchedSigner::new(
                raw_signer,
                generation,
                Arc::downgrade(inner),
            ));
            let loaded = LoadedIdentity {
                generation,
                marker: validated.clone(),
                signer: watched_signer,
            };
            let old = std::mem::replace(
                &mut *held,
                HeldState {
                    generation,
                    loaded: Some(loaded.clone()),
                    invalidation: None,
                },
            );
            inner.invalidation_tx.send_replace(None);
            (old.loaded, loaded)
        };
        drop(old_loaded);

        // Step 4: Best-effort cleanup of replaced identity's old seed file and external items.
        let replaced_fingerprint = match existing_marker {
            Ok(Some(old)) if old.marker != validated.marker => {
                if let Some(old_file) = old.marker.storage.file_name() {
                    let old_path = inner.data_dir.join(old_file);
                    if written_seed_path.as_deref() != Some(old_path.as_path()) {
                        best_effort_remove_file(&old_path);
                    }
                }
                inner.best_effort_delete_external(&old.marker.storage, "replaced identity");
                Some(old.fingerprint)
            }
            Ok(Some(old)) => Some(old.fingerprint),
            Ok(None) | Err(_) => None,
        };

        // Step 5: Persist newly granted tier consent (propagating write failures) and clear
        // stale upgrade dismissals on replace.
        if grants_consent.is_some() || mode == InstallMode::Replace {
            let policy_result = PqIdentityPolicy::change_with(
                &inner.data_dir,
                |path, bytes| (inner.write_file)(path, bytes),
                |policy| {
                    if let Some(tier) = grants_consent {
                        policy.grant_consent(tier);
                    }
                    if mode == InstallMode::Replace {
                        policy.clear_dismissed_upgrades();
                    }
                },
            );
            if let Err(err) = policy_result {
                if grants_consent.is_some() {
                    return Err(CustodyFailure::Persistence {
                        detail: format!("{err:#}"),
                    });
                }
                tracing::warn!(
                    "could not clear dismissed upgrade notices after identity replacement: {err:#}"
                );
            }
        }

        Ok(InstalledIdentity {
            loaded,
            replaced_fingerprint,
        })
    }

    /// Loads, validates, verifies (whole 32-byte pin + fresh local challenge),
    /// ensures marker durability, and caches the saved identity.
    ///
    /// Never creates an identity when absent, and never caches an identity that
    /// fails validation or its local challenge check. Permanent failures on a
    /// readable marker are recorded so [`Self::status`] reports `Unusable`.
    pub(crate) fn load(&self) -> std::result::Result<LoadedIdentity, CustodyFailure> {
        let inner = &self.0;
        if let Some(cached) = inner.read_held().loaded.clone() {
            return Ok(cached);
        }

        let _op = inner.lock_op();
        match super::legacy_migration::unretired_legacy_guard_reason(&inner.data_dir) {
            Ok(Some(reason)) => {
                return Err(CustodyFailure::Persistence {
                    detail: reason.to_owned(),
                });
            }
            Ok(None) => {}
            Err(err) => {
                return Err(CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                });
            }
        }
        let generation = {
            let held = inner.read_held();
            if let Some(cached) = held.loaded.clone() {
                return Ok(cached);
            }
            held.generation
        };

        let validated = match IdentityMarker::read_file(&inner.marker_path) {
            Ok(None) => return Err(CustodyFailure::Absent),
            Ok(Some(v)) => v,
            Err(MarkerReadError::Unsupported { detail }) => {
                return Err(CustodyFailure::Problem(CustodyProblem::unsupported(detail)));
            }
            Err(MarkerReadError::Corrupt { detail }) => {
                return Err(CustodyFailure::Problem(CustodyProblem::permanent(
                    PermanentLossCause::UnreadableMarker,
                    detail,
                )));
            }
            Err(MarkerReadError::Io { detail }) => {
                return Err(CustodyFailure::Problem(CustodyProblem::blocked(
                    CustodyBlockCause::Transient,
                    format!("could not read saved identity record: {detail}"),
                    "Check file permissions on the Shaman data directory and try again.",
                )));
            }
        };

        let fail_load_problem = |problem: CustodyProblem| -> CustodyFailure {
            if problem.disposition == RecoveryDisposition::ConfirmedPermanentLoss {
                inner.record_load_permanent_failure(validated.fingerprint, problem.clone());
            }
            CustodyFailure::Problem(problem)
        };

        if !inner
            .backend
            .is_supported_storage_platform(&validated.marker.storage)
        {
            return Err(fail_load_problem(CustodyProblem::permanent(
                PermanentLossCause::PlatformMismatch,
                format!(
                    "identity marker expects {} from another platform",
                    validated.marker.storage.storage_name()
                ),
            )));
        }

        let raw_signer = match &validated.marker.storage {
            StorageReference::SoftwareFile { file_name } => {
                let seed_path = inner.data_dir.join(file_name);
                match open_software_seed_file(&seed_path) {
                    Ok(signer) => signer,
                    Err(CustodyFailure::Problem(problem)) => {
                        return Err(fail_load_problem(problem));
                    }
                    Err(other) => return Err(other),
                }
            }
            storage => inner
                .backend
                .open(validated.kind, storage)
                .map_err(|err| fail_load_problem(CustodyProblem::from_backend(err)))?,
        };

        // Check algorithm / strategy match and whole 32-byte pin BEFORE signing.
        if raw_signer.kind() != validated.kind {
            return Err(fail_load_problem(CustodyProblem::permanent(
                PermanentLossCause::AlgorithmMismatch,
                format!(
                    "opened {:?}, expected {:?}",
                    raw_signer.kind(),
                    validated.kind
                ),
            )));
        }
        if raw_signer.fingerprint() != validated.fingerprint {
            return Err(fail_load_problem(CustodyProblem::permanent(
                PermanentLossCause::FingerprintMismatch,
                format!(
                    "expected {}, opened {}",
                    validated.fingerprint,
                    raw_signer.fingerprint()
                ),
            )));
        }

        // Verify a fresh local challenge across every component before caching.
        let challenge = inner.challenges.next_challenge().map_err(|err| {
            CustodyFailure::Problem(CustodyProblem::blocked(
                CustodyBlockCause::Transient,
                format!("could not generate local verification challenge: {err:#}"),
                "Try again.",
            ))
        })?;
        if let Err(err) = raw_signer.self_check(&challenge) {
            return Err(fail_load_problem(problem_from_self_check(err)));
        }

        // Re-persist the marker durably before using the identity (covers post-rename
        // crash recovery where a previous run wrote the marker without finishing fsync).
        inner
            .write_marker_once(&validated.marker)
            .map_err(|err| CustodyFailure::Persistence {
                detail: format!("{err:#}"),
            })?;

        let result = {
            let mut held = inner.write_held();
            if held.generation != generation {
                if let Some(invalidation) = &held.invalidation {
                    Err(CustodyFailure::Problem(invalidation.problem.clone()))
                } else if let Some(existing) = held.loaded.clone() {
                    Ok(existing)
                } else {
                    Err(CustodyFailure::Absent)
                }
            } else {
                let watched = IdentitySigner::new(WatchedSigner::new(
                    raw_signer.clone(),
                    generation,
                    Arc::downgrade(inner),
                ));
                let loaded = LoadedIdentity {
                    generation,
                    marker: validated,
                    signer: watched,
                };
                held.loaded = Some(loaded.clone());
                held.invalidation = None;
                inner.invalidation_tx.send_replace(None);
                Ok(loaded)
            }
        };
        drop(raw_signer);
        result
    }

    /// Immediately invalidates the currently loaded identity (discarding both
    /// hybrid components from memory) and records a persistent invalidation
    /// state while preserving `server-identity.json` and stored relationships
    /// until explicit recovery.
    pub(crate) fn invalidate(&self, reason: InvalidationReason) -> u64 {
        let inner = &self.0;
        let current_gen = inner.read_held().generation;
        inner.invalidate_generation(current_gen, reason)
    }

    /// Removes the saved identity marker, any local seed file, and external
    /// storage items (best-effort) as part of an explicit reset. Preserves
    /// per-tier software consent while clearing dismissed upgrade notices.
    pub(crate) fn abandon_for_reset(
        &self,
    ) -> std::result::Result<Option<Fingerprint>, CustodyFailure> {
        let inner = &self.0;
        let _op = inner.lock_op();
        match super::legacy_migration::unretired_legacy_guard_reason(&inner.data_dir) {
            Ok(Some(reason)) => {
                return Err(CustodyFailure::Persistence {
                    detail: reason.to_owned(),
                });
            }
            Ok(None) => {}
            Err(err) => {
                return Err(CustodyFailure::Persistence {
                    detail: format!("{err:#}"),
                });
            }
        }
        let old_marker = IdentityMarker::read_file(&inner.marker_path);

        // Delete local seed file before removing marker so a crash never leaves an unmarked seed.
        if let Ok(Some(old)) = &old_marker
            && let Some(file_name) = old.marker.storage.file_name()
        {
            let seed_path = inner.data_dir.join(file_name);
            remove_file_if_present(&seed_path).map_err(|err| CustodyFailure::Persistence {
                detail: format!("{err:#}"),
            })?;
        }

        // Remove marker even if unreadable so deliberate reset is always an escape hatch.
        remove_file_if_present(&inner.marker_path).map_err(|err| CustodyFailure::Persistence {
            detail: format!("{err:#}"),
        })?;

        // Broadcast under `write_held` and drop cached signer outside the lock before deleting
        // external items.
        let old_loaded = {
            let mut held = inner.write_held();
            let next_gen = held.generation + 1;
            let old = std::mem::replace(
                &mut *held,
                HeldState {
                    generation: next_gen,
                    loaded: None,
                    invalidation: None,
                },
            );
            inner.invalidation_tx.send_replace(None);
            old.loaded
        };
        drop(old_loaded);

        let old_fingerprint = match old_marker {
            Ok(Some(old)) => {
                inner.best_effort_delete_external(&old.marker.storage, "reset identity");
                Some(old.fingerprint)
            }
            Ok(None) | Err(_) => None,
        };

        // Clear upgrade dismissals while preserving per-tier software consent across resets.
        if let Err(err) = PqIdentityPolicy::change_with(
            &inner.data_dir,
            |path, bytes| (inner.write_file)(path, bytes),
            PqIdentityPolicy::clear_dismissed_upgrades,
        ) {
            tracing::warn!("could not clear dismissed upgrade notices during reset: {err:#}");
        }

        Ok(old_fingerprint)
    }

    /// Grants machine-local software consent for `tier` alone.
    pub(crate) fn grant_software_consent(
        &self,
        tier: SoftwareFallbackTier,
    ) -> Result<PqIdentityPolicy> {
        let _op = self.0.lock_op();
        PqIdentityPolicy::change_with(
            &self.0.data_dir,
            |path, bytes| (self.0.write_file)(path, bytes),
            |policy| policy.grant_consent(tier),
        )
    }

    /// Revokes machine-local software consent for `tier` alone without
    /// invalidating any working identity.
    pub(crate) fn revoke_software_consent(
        &self,
        tier: SoftwareFallbackTier,
    ) -> Result<PqIdentityPolicy> {
        let _op = self.0.lock_op();
        PqIdentityPolicy::change_with(
            &self.0.data_dir,
            |path, bytes| (self.0.write_file)(path, bytes),
            |policy| policy.revoke_consent(tier),
        )
    }

    /// Persistently dismisses the voluntary upgrade notice for
    /// `(current_fingerprint, best_available)`.
    pub(crate) fn dismiss_upgrade_notice(
        &self,
        current_fingerprint: &Fingerprint,
        best_available: IdentityKind,
    ) -> Result<PqIdentityPolicy> {
        let _op = self.0.lock_op();
        PqIdentityPolicy::change_with(
            &self.0.data_dir,
            |path, bytes| (self.0.write_file)(path, bytes),
            |policy| policy.dismiss_upgrade(current_fingerprint, best_available),
        )
    }

    /// Subscribes to persistent runtime invalidation updates.
    pub(crate) fn invalidations(&self) -> watch::Receiver<Option<RuntimeInvalidation>> {
        self.0.invalidation_tx.subscribe()
    }

    /// Returns the current generation counter (for diagnostics and tests).
    pub(crate) fn generation(&self) -> u64 {
        self.0.read_held().generation
    }
}

impl CustodyInner {
    fn lock_op(&self) -> std::sync::MutexGuard<'_, ()> {
        self.op_lock
            .lock()
            .expect("identity custody op lock is not poisoned")
    }

    fn read_held(&self) -> std::sync::RwLockReadGuard<'_, HeldState> {
        self.held
            .read()
            .expect("identity custody held state is not poisoned")
    }

    fn write_held(&self) -> std::sync::RwLockWriteGuard<'_, HeldState> {
        self.held
            .write()
            .expect("identity custody held state is not poisoned")
    }

    fn invalidate_generation(&self, generation: u64, reason: InvalidationReason) -> u64 {
        let (next_gen, old_loaded) = {
            let mut held = self.write_held();
            if held.generation != generation {
                return held.generation;
            }
            let fingerprint = held.loaded.as_ref().map(LoadedIdentity::fingerprint);
            let next_gen = generation + 1;
            let invalidation = RuntimeInvalidation {
                generation: next_gen,
                fingerprint,
                problem: CustodyProblem::permanent(reason.cause, reason.detail),
                preserves_relationships: true,
                allows_existing_connections_to_finish: true,
            };
            let old = std::mem::replace(
                &mut *held,
                HeldState {
                    generation: next_gen,
                    loaded: None,
                    invalidation: Some(invalidation.clone()),
                },
            );
            self.invalidation_tx.send_replace(Some(invalidation));
            (next_gen, old.loaded)
        };
        // Drop signer outside the lock to close hardware handles and zeroize software keys.
        drop(old_loaded);
        next_gen
    }

    fn record_load_permanent_failure(&self, fingerprint: Fingerprint, problem: CustodyProblem) {
        let old_loaded = {
            let mut held = self.write_held();
            let next_gen = held.generation + 1;
            let invalidation = RuntimeInvalidation {
                generation: next_gen,
                fingerprint: Some(fingerprint),
                problem,
                preserves_relationships: true,
                allows_existing_connections_to_finish: true,
            };
            let old = std::mem::replace(
                &mut *held,
                HeldState {
                    generation: next_gen,
                    loaded: None,
                    invalidation: Some(invalidation.clone()),
                },
            );
            self.invalidation_tx.send_replace(Some(invalidation));
            old.loaded
        };
        drop(old_loaded);
    }

    fn write_marker_once(&self, marker: &IdentityMarker) -> Result<()> {
        let encoded = marker.to_json_bytes()?;
        (self.write_file)(&self.marker_path, &encoded)
            .with_context(|| format!("write server identity marker {:?}", self.marker_path))
    }

    fn write_new_marker(
        &self,
        marker: &IdentityMarker,
        cleanup_unmarked: impl FnOnce(),
    ) -> Result<MarkerWriteOutcome> {
        let Err(error) = self.write_marker_once(marker) else {
            return Ok(MarkerWriteOutcome::Durable);
        };
        match check_marker_left(&self.marker_path, marker) {
            MarkerLeftAfterError::MatchesNew => Ok(MarkerWriteOutcome::InPlaceUnflushed),
            MarkerLeftAfterError::NotMatching => {
                cleanup_unmarked();
                Err(error)
            }
            MarkerLeftAfterError::Unreadable => Err(error),
        }
    }

    fn best_effort_delete_external(&self, storage: &StorageReference, why: &str) {
        if matches!(storage, StorageReference::SoftwareFile { .. }) {
            return;
        }
        if let Err(err) = self.backend.delete_external(storage) {
            tracing::warn!(
                "could not clean up external identity storage ({why}, {}): {err}",
                storage.storage_name()
            );
        }
    }
}

fn check_marker_left(path: &Path, expected: &IdentityMarker) -> MarkerLeftAfterError {
    match IdentityMarker::read_file(path) {
        Ok(Some(found)) if found.marker == *expected => MarkerLeftAfterError::MatchesNew,
        Ok(_) => MarkerLeftAfterError::NotMatching,
        Err(_) => MarkerLeftAfterError::Unreadable,
    }
}

fn open_software_seed_file(path: &Path) -> std::result::Result<IdentitySigner, CustodyFailure> {
    let bytes = match fs::read(path) {
        Ok(bytes) => {
            // Wrap immediately in Zeroizing so even a permission-check error wipes the seed bytes.
            let bytes = Zeroizing::new(bytes);
            protect_current_user_file(path).map_err(|err| {
                CustodyFailure::Problem(CustodyProblem::blocked(
                    CustodyBlockCause::PermissionDenied,
                    format!("could not enforce owner-only permissions on {path:?}: {err:#}"),
                    "Restrict permissions on the identity seed file to the current user and try \
                     again.",
                ))
            })?;
            bytes
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(CustodyFailure::Problem(CustodyProblem::blocked(
                CustodyBlockCause::TemporarilyMissingDevice,
                format!("the identity seed file {} is missing", path.display()),
                "Restore the seed file, or reset this server's identity with `shaman server \
                 identity reset --yes`.",
            )));
        }
        Err(err) => {
            return Err(CustodyFailure::Problem(CustodyProblem::blocked(
                CustodyBlockCause::Transient,
                format!(
                    "could not read identity seed file {}: {err}",
                    path.display()
                ),
                "Check file permissions and disk access, then try again.",
            )));
        }
    };
    let seed: Zeroizing<[u8; ML_DSA_SEED_LEN]> =
        Zeroizing::new(bytes.as_slice().try_into().map_err(|_| {
            CustodyFailure::Problem(CustodyProblem::permanent(
                PermanentLossCause::CorruptMaterial,
                format!(
                    "expected {ML_DSA_SEED_LEN}-byte ML-DSA-87 seed in {}, found {} bytes",
                    path.display(),
                    bytes.len()
                ),
            ))
        })?);
    Ok(IdentitySigner::new(ScheduledSigner::new_software(
        SoftwareMlDsa87Signer::from_seed(&seed),
        SigningSchedulerConfig::default(),
    )))
}

fn problem_from_self_check(err: SelfCheckError) -> CustodyProblem {
    match err {
        SelfCheckError::Sign(SignError::Transient(msg)) => CustodyProblem::blocked(
            CustodyBlockCause::Transient,
            format!("local identity challenge could not be signed: {msg}"),
            "Try again once the hardware or credential store answers.",
        ),
        SelfCheckError::Sign(SignError::Permanent(msg)) => {
            CustodyProblem::permanent(PermanentLossCause::HardwareRefusal, msg)
        }
        SelfCheckError::Verify(verify_err) => CustodyProblem::permanent(
            PermanentLossCause::CorruptMaterial,
            format!("local identity challenge signature failed verification: {verify_err}"),
        ),
    }
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("delete {path:?}")),
    }
}

fn best_effort_remove_file(path: &Path) {
    if let Err(err) = remove_file_if_present(path) {
        tracing::warn!("could not clean up file {}: {err:#}", path.display());
    }
}

fn probe_plan(controls: &IdentityControls) -> Vec<ProbeTarget> {
    if controls.is_debug_or_cargo_default() {
        return match controls.software_store {
            Some(SoftwareStoreControl::System) => vec![ProbeTarget::SoftwareSystem],
            None | Some(SoftwareStoreControl::File) => Vec::new(),
        };
    }

    match controls.strategy {
        Some(StrategyControl::Hardware) => {
            vec![ProbeTarget::HardwareMlDsa87, ProbeTarget::HardwareMlDsa65]
        }
        Some(StrategyControl::Hybrid) => vec![ProbeTarget::Hybrid],
        Some(StrategyControl::Software) => match controls.software_store {
            Some(SoftwareStoreControl::File) => Vec::new(),
            None | Some(SoftwareStoreControl::System) => vec![ProbeTarget::SoftwareSystem],
        },
        None => match controls.software_store {
            Some(SoftwareStoreControl::File) => vec![
                ProbeTarget::HardwareMlDsa87,
                ProbeTarget::HardwareMlDsa65,
                ProbeTarget::Hybrid,
            ],
            None | Some(SoftwareStoreControl::System) => vec![
                ProbeTarget::HardwareMlDsa87,
                ProbeTarget::HardwareMlDsa65,
                ProbeTarget::Hybrid,
                ProbeTarget::SoftwareSystem,
            ],
        },
    }
}

fn should_stop_probing(
    controls: &IdentityControls,
    target: ProbeTarget,
    result: &CapabilityProbeResult,
) -> bool {
    match target {
        ProbeTarget::HardwareMlDsa87 | ProbeTarget::HardwareMlDsa65 => {
            // Only confirmed lack of support permits descending further in table order.
            !result.is_confirmed_unsupported()
        }
        ProbeTarget::Hybrid => {
            if controls.strategy == Some(StrategyControl::Hybrid) {
                return true;
            }
            match result {
                // In interactive mode, continue to probe software store so the chooser can
                // present the exact secondary guarded software tier beside hybrid.
                CapabilityProbeResult::Available { .. } => {
                    controls.interaction != InteractionMode::Interactive
                }
                CapabilityProbeResult::ConfirmedUnsupported { .. } => false,
                CapabilityProbeResult::Blocked { .. } | CapabilityProbeResult::TimedOut { .. } => {
                    true
                }
            }
        }
        ProbeTarget::SoftwareSystem => true,
    }
}

fn fold_probe_summary(checklist: &[ProbeCheckItem], cancelled: bool, timed_out: bool) -> String {
    if cancelled {
        return "Identity check cancelled".to_owned();
    }
    // Check primary hardware/hybrid capabilities before reporting a partial timeout on a
    // secondary interactive software-store probe.
    if let Some(supported) = checklist.iter().find(|item| {
        item.status == ProbeCheckStatus::Supported && item.target != ProbeTarget::SoftwareSystem
    }) {
        return match &supported.detail {
            Some(place) => format!(
                "Checked machine capabilities: {} available in {place}",
                supported.label
            ),
            None => format!(
                "Checked machine capabilities: {} available",
                supported.label
            ),
        };
    }
    if timed_out {
        return "Identity check timed out after 10 seconds".to_owned();
    }
    if let Some(supported) = checklist
        .iter()
        .find(|item| item.status == ProbeCheckStatus::Supported)
    {
        return match &supported.detail {
            Some(place) => format!(
                "Checked machine capabilities: {} available in {place}",
                supported.label
            ),
            None => format!(
                "Checked machine capabilities: {} available",
                supported.label
            ),
        };
    }
    if let Some(blocked) = checklist
        .iter()
        .find(|item| item.status == ProbeCheckStatus::Blocked)
    {
        return format!("Checked machine capabilities: {} blocked", blocked.label);
    }
    "Checked machine capabilities: only owner-only file storage available".to_owned()
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicU64, AtomicUsize},
    };

    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
    };
    use shaman_identity::{
        CallbackSigner, CompositeSigner, P256PublicKey, SoftwareMlDsa65Signer,
        SoftwareMlDsa87Signer,
    };

    use super::*;
    use crate::serving::{
        hardware::assert_lowercase_domain_terms,
        identity_marker::{
            AppleEnvelopeAlgorithm, AppleKeyEnvelope, expected_apple_envelope_algorithm,
        },
        identity_selection::{
            IDENTITY_CONSENT_REQUIRED_EXIT_CODE, IdentityBuildKind, SoftwareDefaultAction,
            UnsupportedReason,
        },
    };

    // -----------------------------------------------------------------------
    // Deterministic test doubles: ManualClock, SequenceChallengeSource, FakeBackend
    // -----------------------------------------------------------------------

    #[derive(Clone, Default)]
    struct ManualClock(Arc<StdMutex<Duration>>);

    impl ManualClock {
        fn advance(&self, delta: Duration) {
            *self.0.lock().unwrap() += delta;
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }

    #[derive(Clone, Default)]
    struct SequenceChallengeSource {
        counter: Arc<AtomicU64>,
        issued: Arc<StdMutex<Vec<Vec<u8>>>>,
    }

    impl SequenceChallengeSource {
        fn issued(&self) -> Vec<Vec<u8>> {
            self.issued.lock().unwrap().clone()
        }
    }

    impl ChallengeSource for SequenceChallengeSource {
        fn next_challenge(&self) -> Result<Vec<u8>> {
            let n = self.counter.fetch_add(1, Ordering::SeqCst);
            let mut challenge = LOCAL_CHALLENGE_PREFIX.to_vec();
            challenge.extend_from_slice(&n.to_be_bytes());
            challenge.extend_from_slice(&[0x5a; 24]);
            self.issued.lock().unwrap().push(challenge.clone());
            Ok(challenge)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SigningFault {
        None,
        TransientOnce,
        PermanentHardware,
        PermanentSoftware,
        BadSignature,
    }

    struct StoredFakeKey {
        kind: IdentityKind,
        /// Underlying raw signer material.
        signer: Arc<dyn Fn() -> IdentitySigner + Send + Sync>,
        /// Track whether a handle is currently open on this key.
        open_handles: Arc<AtomicUsize>,
        /// Fault injection on signing.
        sign_fault: Arc<StdMutex<SigningFault>>,
        /// Component-level loss injection on open.
        hardware_half_lost: bool,
        software_half_lost: bool,
        /// Optional substitute signer to trigger fingerprint mismatch on open.
        substitute_signer: Option<IdentitySigner>,
    }

    struct FakeHandleSigner {
        inner: IdentitySigner,
        open_handles: Arc<AtomicUsize>,
        sign_fault: Arc<StdMutex<SigningFault>>,
    }

    impl Drop for FakeHandleSigner {
        fn drop(&mut self) {
            self.open_handles.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Signer for FakeHandleSigner {
        fn identity(&self) -> &CanonicalIdentity {
            self.inner.identity()
        }

        fn sign(&self, message: &[u8]) -> std::result::Result<Vec<u8>, SignError> {
            let fault = {
                let mut guard = self.sign_fault.lock().unwrap();
                let current = *guard;
                if current == SigningFault::TransientOnce {
                    *guard = SigningFault::None;
                }
                current
            };
            match fault {
                SigningFault::None => self.inner.sign(message),
                SigningFault::TransientOnce => Err(SignError::transient("device temporarily busy")),
                SigningFault::PermanentHardware => Err(SignError::permanent(
                    "hardware component permanently refused signing",
                )),
                SigningFault::PermanentSoftware => Err(SignError::permanent(
                    "software ML-DSA component permanently failed",
                )),
                SigningFault::BadSignature => {
                    let mut sig = self.inner.sign(message)?;
                    sig[0] ^= 0xff;
                    Ok(sig)
                }
            }
        }
    }

    struct FakeBackendState {
        probe_results: HashMap<ProbeTarget, CapabilityProbeResult>,
        probe_delays: HashMap<ProbeTarget, Duration>,
        /// Optional multi-tick progression during a single slow probe (advances clock & calls
        /// `ctx.tick()` after each increment).
        probe_step_ticks: HashMap<ProbeTarget, Vec<Duration>>,
        probe_cancel_on: Option<(ProbeTarget, ProbeCancellation)>,
        /// Cancel after the Nth tick during a single slow probe (0-indexed).
        probe_cancel_at_tick: Option<(ProbeTarget, usize, ProbeCancellation)>,
        probe_calls: Vec<(ProbeTarget, Vec<u8>, Duration)>,
        create_calls: usize,
        open_calls: usize,
        delete_calls: usize,
        deleted_while_open: usize,
        fail_create: Option<BackendError>,
        fail_open: Option<BackendError>,
        /// Optional hook invoked during `open()` (e.g. to simulate concurrent invalidation).
        on_open_hook: Option<Arc<dyn Fn() + Send + Sync>>,
        create_wrong_kind: Option<IdentityKind>,
        create_initial_fault: SigningFault,
        supported_platform_override: Option<bool>,
        keys: HashMap<String, StoredFakeKey>,
    }

    impl Default for FakeBackendState {
        fn default() -> Self {
            Self {
                probe_results: HashMap::new(),
                probe_delays: HashMap::new(),
                probe_step_ticks: HashMap::new(),
                probe_cancel_on: None,
                probe_cancel_at_tick: None,
                probe_calls: Vec::new(),
                create_calls: 0,
                open_calls: 0,
                delete_calls: 0,
                deleted_while_open: 0,
                fail_create: None,
                fail_open: None,
                on_open_hook: None,
                create_wrong_kind: None,
                create_initial_fault: SigningFault::None,
                supported_platform_override: Some(true),
                keys: HashMap::new(),
            }
        }
    }

    struct FakeIdentityBackend {
        clock: ManualClock,
        state: StdMutex<FakeBackendState>,
    }

    impl FakeIdentityBackend {
        fn new(clock: ManualClock) -> Self {
            Self {
                clock,
                state: StdMutex::default(),
            }
        }

        fn state(&self) -> std::sync::MutexGuard<'_, FakeBackendState> {
            self.state.lock().unwrap()
        }

        fn set_probe(&self, target: ProbeTarget, result: CapabilityProbeResult) {
            self.state().probe_results.insert(target, result);
        }

        fn set_probe_delay(&self, target: ProbeTarget, delay: Duration) {
            self.state().probe_delays.insert(target, delay);
        }

        fn total_calls(&self) -> usize {
            let s = self.state();
            s.probe_calls.len() + s.create_calls + s.open_calls + s.delete_calls
        }

        fn live_key_count(&self) -> usize {
            self.state().keys.len()
        }

        fn storage_key(storage: &StorageReference) -> String {
            serde_json::to_string(storage).unwrap()
        }

        fn set_sign_fault(&self, storage: &StorageReference, fault: SigningFault) {
            let key_id = Self::storage_key(storage);
            let s = self.state();
            let entry = s.keys.get(&key_id).expect("stored fake key");
            *entry.sign_fault.lock().unwrap() = fault;
        }

        fn lose_hardware_half(&self, storage: &StorageReference) {
            let key_id = Self::storage_key(storage);
            self.state()
                .keys
                .get_mut(&key_id)
                .expect("stored fake key")
                .hardware_half_lost = true;
        }

        fn lose_software_half(&self, storage: &StorageReference) {
            let key_id = Self::storage_key(storage);
            self.state()
                .keys
                .get_mut(&key_id)
                .expect("stored fake key")
                .software_half_lost = true;
        }

        fn substitute_key(&self, storage: &StorageReference, replacement: IdentitySigner) {
            let key_id = Self::storage_key(storage);
            self.state()
                .keys
                .get_mut(&key_id)
                .expect("stored fake key")
                .substitute_signer = Some(replacement);
        }
    }

    fn fresh_real_signer(kind: IdentityKind) -> IdentitySigner {
        match kind {
            IdentityKind::HardwareMlDsa87 => {
                let (sw, _) = SoftwareMlDsa87Signer::generate().unwrap();
                let id = CanonicalIdentity::hardware_ml_dsa_87(sw.public_key_bytes());
                let sw = Arc::new(sw);
                IdentitySigner::new(CallbackSigner::new(id, move |m| {
                    sw.sign_pure(m).map(|s| s.to_vec())
                }))
            }
            IdentityKind::HardwareMlDsa65 => {
                let (sw, _) = SoftwareMlDsa65Signer::generate().unwrap();
                let id = CanonicalIdentity::hardware_ml_dsa_65(sw.public_key_bytes());
                let sw = Arc::new(sw);
                IdentitySigner::new(CallbackSigner::new(id, move |m| {
                    sw.sign_pure(m).map(|s| s.to_vec())
                }))
            }
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
                let (mldsa65, _) = SoftwareMlDsa65Signer::generate().unwrap();
                let rng = SystemRandom::new();
                let pkcs8 =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
                let p256 = Arc::new(
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                        .unwrap(),
                );
                let pub_key = P256PublicKey::from_uncompressed(p256.public_key().as_ref()).unwrap();
                IdentitySigner::new(CompositeSigner::new(mldsa65, pub_key, move |m_prime| {
                    let rng = SystemRandom::new();
                    p256.sign(&rng, m_prime)
                        .map(|sig| sig.as_ref().to_vec())
                        .map_err(|_| SignError::permanent("fake p256 failed"))
                }))
            }
            IdentityKind::SoftwareMlDsa87 => {
                let (sw, _) = SoftwareMlDsa87Signer::generate().unwrap();
                IdentitySigner::new(sw)
            }
        }
    }

    fn make_storage_for(target: BackendCreateTarget) -> StorageReference {
        match target {
            BackendCreateTarget::HardwareMlDsa87 => {
                let (_, checksum) =
                    AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, b"fake-enclave-87")
                        .unwrap();
                StorageReference::MacosSecureEnclave {
                    item: ItemId::random(),
                    envelope_checksum: checksum,
                }
            }
            BackendCreateTarget::HardwareMlDsa65 => {
                let (_, checksum) =
                    AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa65, b"fake-enclave-65")
                        .unwrap();
                StorageReference::MacosSecureEnclave {
                    item: ItemId::random(),
                    envelope_checksum: checksum,
                }
            }
            BackendCreateTarget::Hybrid => {
                let (_, checksum) =
                    AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::P256, b"fake-enclave-p256")
                        .unwrap();
                StorageReference::MacosHybrid {
                    p256_enclave_item: ItemId::random(),
                    p256_envelope_checksum: checksum,
                    ml_dsa_65_keychain_item: ItemId::random(),
                }
            }
            BackendCreateTarget::SoftwareSystem => StorageReference::MacosKeychain {
                item: ItemId::random(),
            },
        }
    }

    impl IdentityBackend for FakeIdentityBackend {
        fn platform_names(&self) -> PlatformStorageNames {
            PlatformStorageNames {
                hardware: "the Secure Enclave".to_owned(),
                hybrid: "the Secure Enclave and login keychain".to_owned(),
                software_system: "the login keychain".to_owned(),
                software_file: "an owner-only file in the data directory".to_owned(),
            }
        }

        fn is_supported_storage_platform(&self, storage: &StorageReference) -> bool {
            self.state()
                .supported_platform_override
                .unwrap_or_else(|| storage.is_native_platform())
        }

        fn probe_capability(
            &self,
            target: ProbeTarget,
            ctx: &mut ProbeStepContext<'_>,
        ) -> CapabilityProbeResult {
            let challenge = ctx.challenge().to_vec();
            let remaining_budget = ctx.remaining_budget();
            let (delay, step_ticks, cancel_trigger, cancel_at_tick, result) = {
                let mut s = self.state();
                s.probe_calls
                    .push((target, challenge.clone(), remaining_budget));
                let delay = s.probe_delays.get(&target).copied().unwrap_or_default();
                let step_ticks = s.probe_step_ticks.get(&target).cloned().unwrap_or_default();
                let cancel_trigger = s
                    .probe_cancel_on
                    .as_ref()
                    .filter(|(t, _)| *t == target)
                    .map(|(_, c)| c.clone());
                let cancel_at_tick = s
                    .probe_cancel_at_tick
                    .as_ref()
                    .filter(|(t, _, _)| *t == target)
                    .map(|(_, idx, c)| (*idx, c.clone()));
                let result = s.probe_results.get(&target).cloned().unwrap_or_else(|| {
                    CapabilityProbeResult::ConfirmedUnsupported {
                        reason: UnsupportedReason::NoHardware,
                        detail: format!("{target:?} not supported"),
                        remedy: None,
                    }
                });
                (delay, step_ticks, cancel_trigger, cancel_at_tick, result)
            };

            if !step_ticks.is_empty() {
                for (tick_idx, delta) in step_ticks.into_iter().enumerate() {
                    self.clock.advance(delta);
                    if let Some((target_tick, cancel)) = &cancel_at_tick
                        && tick_idx == *target_tick
                    {
                        cancel.cancel();
                    }
                    match ctx.tick() {
                        ProbeStepTick::Continue { .. } => {}
                        ProbeStepTick::Cancelled => {
                            return CapabilityProbeResult::Blocked {
                                cause: CustodyBlockCause::Transient,
                                detail: "cancelled in-flight".to_owned(),
                                remediation: "Retry probe.".to_owned(),
                            };
                        }
                        ProbeStepTick::TimedOut => {
                            return CapabilityProbeResult::TimedOut {
                                detail: "single probe exceeded 10s budget in-flight".to_owned(),
                            };
                        }
                    }
                }
            } else if !delay.is_zero() {
                self.clock.advance(delay);
                let _ = ctx.tick();
            }
            if let Some(cancel) = cancel_trigger {
                cancel.cancel();
            }

            // When available, exercise a real temporary key against the fresh local challenge
            // and immediately dispose of it (zero orphans).
            if matches!(result, CapabilityProbeResult::Available { .. }) {
                let temp_kind = match target {
                    ProbeTarget::HardwareMlDsa87 => IdentityKind::HardwareMlDsa87,
                    ProbeTarget::HardwareMlDsa65 => IdentityKind::HardwareMlDsa65,
                    ProbeTarget::Hybrid => IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                    ProbeTarget::SoftwareSystem => IdentityKind::SoftwareMlDsa87,
                };
                let temp_signer = fresh_real_signer(temp_kind);
                temp_signer
                    .self_check(&challenge)
                    .expect("temporary probe key must pass fresh local challenge");
                drop(temp_signer);
            }

            result
        }

        fn create(
            &self,
            target: BackendCreateTarget,
            _label: &str,
        ) -> std::result::Result<BackendCreatedKey, BackendError> {
            let mut s = self.state();
            s.create_calls += 1;
            if let Some(err) = s.fail_create.clone() {
                return Err(err);
            }
            let kind = s.create_wrong_kind.unwrap_or(match target {
                BackendCreateTarget::HardwareMlDsa87 => IdentityKind::HardwareMlDsa87,
                BackendCreateTarget::HardwareMlDsa65 => IdentityKind::HardwareMlDsa65,
                BackendCreateTarget::Hybrid => IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                BackendCreateTarget::SoftwareSystem => IdentityKind::SoftwareMlDsa87,
            });
            let storage = make_storage_for(target);
            let base_signer = fresh_real_signer(kind);
            let open_handles = Arc::new(AtomicUsize::new(1));
            let sign_fault = Arc::new(StdMutex::new(s.create_initial_fault));

            let watched = IdentitySigner::new(FakeHandleSigner {
                inner: base_signer.clone(),
                open_handles: Arc::clone(&open_handles),
                sign_fault: Arc::clone(&sign_fault),
            });
            let key_id = Self::storage_key(&storage);
            s.keys.insert(
                key_id,
                StoredFakeKey {
                    kind,
                    signer: Arc::new(move || base_signer.clone()),
                    open_handles,
                    sign_fault,
                    hardware_half_lost: false,
                    software_half_lost: false,
                    substitute_signer: None,
                },
            );
            Ok(BackendCreatedKey {
                storage,
                signer: watched,
            })
        }

        fn open(
            &self,
            _kind: IdentityKind,
            storage: &StorageReference,
        ) -> std::result::Result<IdentitySigner, BackendError> {
            let hook = {
                let mut s = self.state();
                s.open_calls += 1;
                s.on_open_hook.clone()
            };
            if let Some(hook) = hook {
                hook();
            }
            let s = self.state();
            if let Some(err) = s.fail_open.clone() {
                return Err(err);
            }
            let key_id = Self::storage_key(storage);
            let Some(stored) = s.keys.get(&key_id) else {
                return Err(BackendError::Permanent {
                    cause: PermanentLossCause::KeyErased,
                    detail: "stored key not found in backend".to_owned(),
                });
            };
            if stored.hardware_half_lost {
                return Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    detail: "hardware P-256 component is gone or refused".to_owned(),
                });
            }
            if stored.software_half_lost {
                return Err(BackendError::Permanent {
                    cause: PermanentLossCause::CorruptMaterial,
                    detail: "software ML-DSA-65 component is missing or corrupt".to_owned(),
                });
            }
            let _ = stored.kind;
            let inner = stored
                .substitute_signer
                .clone()
                .unwrap_or_else(|| (stored.signer)());
            stored.open_handles.fetch_add(1, Ordering::SeqCst);
            Ok(IdentitySigner::new(FakeHandleSigner {
                inner,
                open_handles: Arc::clone(&stored.open_handles),
                sign_fault: Arc::clone(&stored.sign_fault),
            }))
        }

        fn delete_external(
            &self,
            storage: &StorageReference,
        ) -> std::result::Result<(), BackendError> {
            let mut s = self.state();
            s.delete_calls += 1;
            let key_id = Self::storage_key(storage);
            if let Some(stored) = s.keys.remove(&key_id)
                && stored.open_handles.load(Ordering::SeqCst) > 0
            {
                s.deleted_while_open += 1;
            }
            Ok(())
        }
    }

    struct Harness {
        dir: tempfile::TempDir,
        clock: ManualClock,
        challenges: SequenceChallengeSource,
        backend: Arc<FakeIdentityBackend>,
        custody: IdentityCustody,
    }

    impl Harness {
        fn new(warns_of_software: bool) -> Self {
            Self::with_writer(warns_of_software, Arc::new(replace_private_file))
        }

        fn with_writer(warns_of_software: bool, write_file: AtomicFileWriter) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let clock = ManualClock::default();
            let challenges = SequenceChallengeSource::default();
            let backend = Arc::new(FakeIdentityBackend::new(clock.clone()));
            let custody = IdentityCustody::new(IdentityCustodyConfig {
                data_dir: dir.path().to_owned(),
                channel: "test".to_owned(),
                warns_of_software,
                backend: backend.clone(),
                clock: Arc::new(clock.clone()),
                challenges: Arc::new(challenges.clone()),
                write_file,
            });
            Self {
                dir,
                clock,
                challenges,
                backend,
                custody,
            }
        }
    }

    fn unsupported(reason: UnsupportedReason, detail: &str) -> CapabilityProbeResult {
        CapabilityProbeResult::ConfirmedUnsupported {
            reason,
            detail: detail.to_owned(),
            remedy: None,
        }
    }

    fn available(label: &str) -> CapabilityProbeResult {
        CapabilityProbeResult::Available {
            storage_label: label.to_owned(),
        }
    }

    // -----------------------------------------------------------------------
    // Tests covering every acceptance criterion in #1133
    // -----------------------------------------------------------------------

    #[test]
    fn status_reads_record_without_touching_hardware_and_distinguishes_states() {
        let h = Harness::new(true);

        // Absent
        let st = h.custody.status().unwrap();
        assert_eq!(st.record, IdentityRecordState::Absent);
        assert_eq!(
            h.backend.total_calls(),
            0,
            "status must never touch hardware"
        );

        // Corrupt / unreadable marker is never mistaken for Absent.
        fs::write(h.dir.path().join(IDENTITY_MARKER_FILE), b"{ corrupt").unwrap();
        let st = h.custody.status().unwrap();
        assert!(matches!(
            st.record,
            IdentityRecordState::Unreadable {
                problem: CustodyProblem {
                    disposition: RecoveryDisposition::ConfirmedPermanentLoss,
                    ..
                },
                ..
            }
        ));
        assert_eq!(h.backend.total_calls(), 0);

        // Unsupported future marker preserves state and shows exact update wording.
        fs::write(
            h.dir.path().join(IDENTITY_MARKER_FILE),
            br#"{"format": 9, "strategy": "hardware", "algorithm": "ml_dsa_87", "fingerprint": "00", "storage": {}}"#,
        )
        .unwrap();
        let st = h.custody.status().unwrap();
        assert!(matches!(
            st.record,
            IdentityRecordState::Unsupported {
                message: UNKNOWN_IDENTITY_MESSAGE,
                ..
            }
        ));
        assert_eq!(h.backend.total_calls(), 0);

        // Clean up and install a real hybrid identity, then verify status touches zero hardware
        // on a fresh IdentityCustody instance (simulating restart).
        fs::remove_file(h.dir.path().join(IDENTITY_MARKER_FILE)).unwrap();
        let prepared = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = h.custody.verify(prepared).unwrap();
        let installed = h.custody.install(verified, InstallMode::FirstUse).unwrap();

        let fresh_backend = Arc::new(FakeIdentityBackend::new(h.clock.clone()));
        let fresh_custody = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: fresh_backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        let st = fresh_custody.status().unwrap();
        assert_eq!(fresh_backend.total_calls(), 0);
        match st.record {
            IdentityRecordState::Present(summary) => {
                assert_eq!(summary.fingerprint, installed.loaded.fingerprint());
                assert_eq!(summary.kind, IdentityKind::HybridMlDsa65EcdsaP256Sha512);
                assert_eq!(
                    summary.software_warning, None,
                    "hybrid must never carry a persistent software warning"
                );
                assert_lowercase_domain_terms(&summary.summary_line);
            }
            other => panic!("expected Present, got {other:?}"),
        }
    }

    #[test]
    fn probe_enforces_ten_second_budget_emits_2s_and_8s_milestones_and_never_descends_on_timeout() {
        let h = Harness::new(true);
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 87"),
        );
        h.backend
            .set_probe_delay(ProbeTarget::HardwareMlDsa87, Duration::from_secs(3));
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa65,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 65"),
        );
        h.backend
            .set_probe_delay(ProbeTarget::HardwareMlDsa65, Duration::from_secs(6));
        // At t = 9s, hybrid starts with 1s remaining and takes 2s -> total 11s > 10s budget!
        h.backend.set_probe(
            ProbeTarget::Hybrid,
            available("the Secure Enclave and login keychain"),
        );
        h.backend
            .set_probe_delay(ProbeTarget::Hybrid, Duration::from_secs(2));
        h.backend
            .set_probe(ProbeTarget::SoftwareSystem, available("the login keychain"));

        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let cancel = ProbeCancellation::new();
        let mut seen = Vec::new();
        let outcome = h.custody.probe(&controls, &cancel, &mut |p| seen.push(p));

        let ProbeOutcome::Completed(report) = outcome else {
            panic!("expected Completed with timeout");
        };
        assert!(report.timed_out);
        assert!(!report.cancelled);
        assert!(
            seen.iter()
                .any(|p| p.wait_stage == ProbeWaitStage::SlowWait)
        );
        assert!(seen.iter().any(|p| {
            p.wait_stage == ProbeWaitStage::ExtendedWait
                && p.wait_notice
                    .is_some_and(|n| n.contains("Nothing has been created or changed"))
        }));
        // SoftwareSystem must NEVER have been probed after Hybrid timed out.
        assert_eq!(report.capabilities.get(ProbeTarget::SoftwareSystem), None);

        // Selection must return Remediation(TimedOut), never descend to software!
        let decision = report.evaluate(&controls, &PqIdentityPolicy::default());
        match decision {
            SelectionDecision::Remediation(rem) => {
                assert_eq!(rem.cause, CustodyBlockCause::TimedOut);
                assert!(rem.retryable);
                assert_lowercase_domain_terms(&rem.remediation);
            }
            other => panic!("expected Remediation(TimedOut), got {other:?}"),
        }
    }

    #[test]
    fn probe_cancellation_stops_immediately_and_changes_nothing() {
        let h = Harness::new(true);
        let cancel = ProbeCancellation::new();
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 87"),
        );
        h.backend.state().probe_cancel_on = Some((ProbeTarget::HardwareMlDsa87, cancel.clone()));
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa65,
            available("the Secure Enclave"),
        );

        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };
        let mut updates = Vec::new();
        let outcome = h
            .custody
            .probe(&controls, &cancel, &mut |p| updates.push(p));

        match outcome {
            ProbeOutcome::Cancelled {
                report,
                explanation,
            } => {
                assert!(report.cancelled);
                assert!(explanation.contains("nothing was created or changed"));
                assert_eq!(
                    h.backend.state().probe_calls.len(),
                    1,
                    "subsequent targets must not be probed after cancel"
                );
                assert_eq!(
                    h.custody.status().unwrap().record,
                    IdentityRecordState::Absent
                );
            }
            other => panic!("expected Cancelled, got {other:?}"),
        }
    }

    #[test]
    fn missing_permissions_and_unknown_support_stop_without_descending() {
        for (cause, detail, remediation) in [
            (
                CustodyBlockCause::PermissionDenied,
                "this user may not access /dev/tpmrm0",
                "Run `sudo usermod -aG tss \"$USER\"` and try again.",
            ),
            (
                CustodyBlockCause::UnknownSupport,
                "unexpected hardware error code 0xdead",
                "Check hardware status and try again.",
            ),
        ] {
            let h = Harness::new(true);
            h.backend.set_probe(
                ProbeTarget::HardwareMlDsa87,
                unsupported(UnsupportedReason::DeferredPlatformSupport, "deferred"),
            );
            h.backend.set_probe(
                ProbeTarget::HardwareMlDsa65,
                unsupported(UnsupportedReason::DeferredPlatformSupport, "deferred"),
            );
            h.backend.set_probe(
                ProbeTarget::Hybrid,
                CapabilityProbeResult::Blocked {
                    cause,
                    detail: detail.to_owned(),
                    remediation: remediation.to_owned(),
                },
            );
            h.backend.set_probe(
                ProbeTarget::SoftwareSystem,
                available("the Secret Service keyring"),
            );

            let controls = IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: None,
                software_store: None,
                interaction: InteractionMode::Unattended,
            };
            let ProbeOutcome::Completed(report) =
                h.custody
                    .probe(&controls, &ProbeCancellation::new(), &mut |_| {})
            else {
                panic!("expected Completed");
            };
            // Must NOT even probe SoftwareSystem when Hybrid is blocked!
            assert_eq!(report.capabilities.get(ProbeTarget::SoftwareSystem), None);
            match report.evaluate(&controls, &PqIdentityPolicy::default()) {
                SelectionDecision::Remediation(rem) => {
                    assert_eq!(rem.cause, cause);
                    assert!(rem.retryable);
                }
                other => panic!("expected Remediation for {cause:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn debug_default_skips_hardware_and_creates_owner_only_seed_file_quietly() {
        let h = Harness::new(false);
        let controls = IdentityControls {
            build: IdentityBuildKind::Debug,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            h.custody
                .probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        assert_eq!(
            h.backend.total_calls(),
            0,
            "debug default must never touch hardware or credential stores"
        );
        let decision = report.evaluate(&controls, &PqIdentityPolicy::default());
        let SelectionDecision::Ready {
            target, warning, ..
        } = decision
        else {
            panic!("expected Ready, got {decision:?}");
        };
        assert_eq!(target, SelectedTarget::Software(SoftwareFallbackTier::File));
        assert_eq!(warning, None);

        let prepared = h
            .custody
            .prepare(PrepareRequest {
                target,
                grants_consent: None,
            })
            .unwrap();
        let verified = h.custody.verify(prepared).unwrap();
        let installed = h.custody.install(verified, InstallMode::FirstUse).unwrap();

        let marker_path = h.dir.path().join(IDENTITY_MARKER_FILE);
        let seed_file = installed.loaded.marker.marker.storage.file_name().unwrap();
        let seed_path = h.dir.path().join(seed_file);
        assert!(marker_path.exists());
        assert!(seed_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&marker_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&seed_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Reload on a fresh IdentityCustody instance and verify signature round-trip.
        let reloaded_custody = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: false,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        let reloaded = reloaded_custody.load().unwrap();
        assert_eq!(reloaded.fingerprint(), installed.loaded.fingerprint());
        assert_eq!(reloaded.kind(), IdentityKind::SoftwareMlDsa87);
        let sig = reloaded.signer.sign(b"hello pq").unwrap();
        reloaded.identity().verify(b"hello pq", &sig).unwrap();
    }

    #[test]
    fn unattended_missing_consent_refuses_while_explicit_cli_and_persisted_consent_succeed() {
        let h = Harness::new(true);
        for t in [
            ProbeTarget::HardwareMlDsa87,
            ProbeTarget::HardwareMlDsa65,
            ProbeTarget::Hybrid,
            ProbeTarget::SoftwareSystem,
        ] {
            h.backend
                .set_probe(t, unsupported(UnsupportedReason::NoHardware, "unavailable"));
        }

        let unattended = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            h.custody
                .probe(&unattended, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        let policy = PqIdentityPolicy::read(h.dir.path()).unwrap();
        match report.evaluate(&unattended, &policy) {
            SelectionDecision::Refused(refusal) => {
                assert_eq!(refusal.exit_code, IDENTITY_CONSENT_REQUIRED_EXIT_CODE);
                assert_eq!(refusal.tier, SoftwareFallbackTier::File);
                assert!(refusal.remedy.contains("--identity software"));
                assert!(refusal.remedy.contains("SHAMAN_IDENTITY_STORE=file"));
                assert!(refusal.leaves_local_sessions_usable);
            }
            other => panic!("expected Refused, got {other:?}"),
        }

        // Explicit --identity software + SHAMAN_IDENTITY_STORE=file grants & persists file consent.
        let explicit_file = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Software),
            software_store: Some(SoftwareStoreControl::File),
            interaction: InteractionMode::Unattended,
        };
        let SelectionDecision::Ready {
            target,
            grants_consent,
            ..
        } = report.evaluate(&explicit_file, &policy)
        else {
            panic!("expected Ready for explicit file consent");
        };
        assert_eq!(grants_consent, Some(SoftwareFallbackTier::File));
        let prepared = h
            .custody
            .prepare(PrepareRequest {
                target,
                grants_consent,
            })
            .unwrap();
        let verified = h.custody.verify(prepared).unwrap();
        let installed = h.custody.install(verified, InstallMode::FirstUse).unwrap();

        // Consent persisted in server-identity-policy.json (file=true, system=false).
        let persisted = PqIdentityPolicy::read(h.dir.path()).unwrap();
        assert!(persisted.allows_software(SoftwareFallbackTier::File));
        assert!(!persisted.allows_software(SoftwareFallbackTier::System));

        // Revoking consent does NOT invalidate the working identity.
        h.custody
            .revoke_software_consent(SoftwareFallbackTier::File)
            .unwrap();
        assert!(installed.loaded.signer.sign(b"still works").is_ok());

        // Re-grant consent, reset identity, verify consent survives reset AND hardware is
        // still preferred again on future creation!
        h.custody
            .grant_software_consent(SoftwareFallbackTier::File)
            .unwrap();
        h.custody.abandon_for_reset().unwrap();
        let after_reset = PqIdentityPolicy::read(h.dir.path()).unwrap();
        assert!(after_reset.allows_software(SoftwareFallbackTier::File));

        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            available("the Secure Enclave"),
        );
        let ProbeOutcome::Completed(hw_report) =
            h.custody
                .probe(&unattended, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        match hw_report.evaluate(&unattended, &after_reset) {
            SelectionDecision::Ready { target, .. } => {
                assert_eq!(
                    target,
                    SelectedTarget::HardwareMlDsa87,
                    "future creation must prefer newly available hardware even when software \
                     consent is persisted"
                );
            }
            other => panic!("expected HardwareMlDsa87, got {other:?}"),
        }
    }

    #[test]
    fn fresh_local_challenges_are_distinct_across_probe_verify_and_load() {
        let h = Harness::new(true);
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            available("the Secure Enclave"),
        );
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let _ = h
            .custody
            .probe(&controls, &ProbeCancellation::new(), &mut |_| {});
        let prepared = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let verified = h.custody.verify(prepared).unwrap();
        let _ = h.custody.install(verified, InstallMode::FirstUse).unwrap();

        // Load on a fresh custody instance to trigger a fresh load self-check.
        let reloaded_custody = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        let _ = reloaded_custody.load().unwrap();

        let issued = h.challenges.issued();
        assert_eq!(issued.len(), 3, "probe + verify + load = 3 challenges");
        assert_ne!(issued[0], issued[1]);
        assert_ne!(issued[1], issued[2]);
        assert_ne!(issued[0], issued[2]);
    }

    #[test]
    fn atomic_persistence_and_orphan_cleanup_on_disk_failures() {
        // Case A: marker write fails BEFORE rename -> external key deleted (handle closed first!)
        let fail_marker: AtomicFileWriter = Arc::new(|path, bytes| {
            if path.file_name().and_then(|n| n.to_str()) == Some(IDENTITY_MARKER_FILE) {
                anyhow::bail!("simulated disk full before rename");
            }
            replace_private_file(path, bytes)
        });
        let h = Harness::with_writer(true, fail_marker);
        let prepared = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let verified = h.custody.verify(prepared).unwrap();
        assert_eq!(h.backend.live_key_count(), 1);

        let err = h
            .custody
            .install(verified, InstallMode::FirstUse)
            .err()
            .expect("marker write failure must fail install");
        assert!(matches!(err, CustodyFailure::Persistence { .. }));
        assert_eq!(
            h.backend.live_key_count(),
            0,
            "unmarked orphan key must be deleted"
        );
        assert_eq!(
            h.backend.state().deleted_while_open,
            0,
            "handle must be dropped BEFORE deleting external key"
        );
        assert!(!h.dir.path().join(IDENTITY_MARKER_FILE).exists());

        // Case B: marker write fails AFTER rename (post-rename fsync failure) ->
        // external key MUST NOT be deleted because marker IS in place on disk!
        let fail_after_rename_count = Arc::new(AtomicUsize::new(0));
        let fail_counter = Arc::clone(&fail_after_rename_count);
        let post_rename_fail: AtomicFileWriter = Arc::new(move |path, bytes| {
            replace_private_file(path, bytes)?;
            if path.file_name().and_then(|n| n.to_str()) == Some(IDENTITY_MARKER_FILE)
                && fail_counter.fetch_add(1, Ordering::SeqCst) < 2
            {
                anyhow::bail!("simulated post-rename directory fsync failure");
            }
            Ok(())
        });
        let h2 = Harness::with_writer(true, post_rename_fail);
        let prepared = h2
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let verified = h2.custody.verify(prepared).unwrap();
        let fp = verified.fingerprint();
        let err = h2
            .custody
            .install(verified, InstallMode::FirstUse)
            .err()
            .expect("unflushed marker must not be used before durable");
        assert!(matches!(err, CustodyFailure::Persistence { .. }));
        assert_eq!(
            h2.backend.live_key_count(),
            1,
            "key named by in-place marker must NEVER be deleted"
        );
        // Next load succeeds (re-persisting marker durably on the 3rd write).
        let loaded = h2.custody.load().unwrap();
        assert_eq!(loaded.fingerprint(), fp);

        // Case C: FirstUse refuses to overwrite an unreadable marker and cleans up the candidate.
        let h3 = Harness::new(true);
        fs::write(h3.dir.path().join(IDENTITY_MARKER_FILE), b"corrupt!!!").unwrap();
        let prepared = h3
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = h3.custody.verify(prepared).unwrap();
        let err = h3
            .custody
            .install(verified, InstallMode::FirstUse)
            .err()
            .expect("must refuse to mint over unreadable marker");
        assert!(matches!(err, CustodyFailure::AlreadyExists { .. }));
        assert_eq!(
            h3.backend.live_key_count(),
            0,
            "unused verified candidate must be cleaned up"
        );
        assert_eq!(
            fs::read(h3.dir.path().join(IDENTITY_MARKER_FILE)).unwrap(),
            b"corrupt!!!"
        );
    }

    #[test]
    fn whole_pin_check_and_component_loss_at_load_and_during_signing() {
        // 1. Hybrid: loss of hardware P-256 half at load -> ConfirmedPermanentLoss
        let h = Harness::new(true);
        let prepared = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = h.custody.verify(prepared).unwrap();
        let installed = h.custody.install(verified, InstallMode::FirstUse).unwrap();
        let storage = installed.loaded.marker.marker.storage.clone();

        h.backend.lose_hardware_half(&storage);
        let fresh = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        match fresh.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::ConfirmedPermanentLoss);
                assert_eq!(p.permanent_cause, Some(PermanentLossCause::HardwareRefusal));
            }
            other => panic!("expected HardwareRefusal, got {other:?}"),
        }

        // 2. Hybrid: loss of software ML-DSA-65 half at load -> ConfirmedPermanentLoss
        let h2 = Harness::new(true);
        let prepared = h2
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = h2.custody.verify(prepared).unwrap();
        let installed = h2.custody.install(verified, InstallMode::FirstUse).unwrap();
        let storage2 = installed.loaded.marker.marker.storage.clone();

        h2.backend.lose_software_half(&storage2);
        let fresh2 = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h2.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h2.backend.clone(),
            clock: Arc::new(h2.clock.clone()),
            challenges: Arc::new(h2.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        match fresh2.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::ConfirmedPermanentLoss);
                assert_eq!(p.permanent_cause, Some(PermanentLossCause::CorruptMaterial));
            }
            other => panic!("expected CorruptMaterial, got {other:?}"),
        }

        // 3. Whole-pin substitution at load -> ConfirmedPermanentLoss(FingerprintMismatch)
        let h3 = Harness::new(true);
        let prepared = h3
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa65,
                grants_consent: None,
            })
            .unwrap();
        let verified = h3.custody.verify(prepared).unwrap();
        let installed = h3.custody.install(verified, InstallMode::FirstUse).unwrap();
        let storage3 = installed.loaded.marker.marker.storage.clone();
        h3.backend
            .substitute_key(&storage3, fresh_real_signer(IdentityKind::HardwareMlDsa65));
        let fresh3 = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h3.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h3.backend.clone(),
            clock: Arc::new(h3.clock.clone()),
            challenges: Arc::new(h3.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        match fresh3.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::ConfirmedPermanentLoss);
                assert_eq!(
                    p.permanent_cause,
                    Some(PermanentLossCause::FingerprintMismatch)
                );
            }
            other => panic!("expected FingerprintMismatch, got {other:?}"),
        }

        // 4. Permanent signing failure of EITHER hybrid component immediately invalidates
        // the whole loaded identity, while transient signing failure does NOT invalidate.
        for fault in [
            SigningFault::PermanentHardware,
            SigningFault::PermanentSoftware,
        ] {
            let h4 = Harness::new(true);
            let mut invalidations = h4.custody.invalidations();
            let prepared = h4
                .custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .unwrap();
            let verified = h4.custody.verify(prepared).unwrap();
            let installed = h4.custody.install(verified, InstallMode::FirstUse).unwrap();
            let storage4 = installed.loaded.marker.marker.storage.clone();
            let gen_before = installed.loaded.generation;

            // Transient signing error leaves the loaded identity valid!
            h4.backend
                .set_sign_fault(&storage4, SigningFault::TransientOnce);
            assert!(
                installed
                    .loaded
                    .signer
                    .sign(b"transient")
                    .unwrap_err()
                    .is_transient()
            );
            assert!(invalidations.borrow().is_none());
            assert!(installed.loaded.signer.sign(b"recovered").is_ok());

            // Permanent signing failure invalidates the entire loaded identity immediately!
            h4.backend.set_sign_fault(&storage4, fault);
            assert!(
                installed
                    .loaded
                    .signer
                    .sign(b"boom")
                    .unwrap_err()
                    .is_permanent()
            );
            assert_eq!(h4.custody.generation(), gen_before + 1);
            let inv = invalidations
                .borrow_and_update()
                .clone()
                .expect("persistent invalidation must be emitted");
            assert_eq!(inv.fingerprint, Some(installed.loaded.fingerprint()));
            assert!(inv.preserves_relationships);
            assert!(inv.allows_existing_connections_to_finish);
            assert_eq!(
                inv.problem.disposition,
                RecoveryDisposition::ConfirmedPermanentLoss
            );
            // Status reports Unusable while preserving server-identity.json until explicit recovery.
            assert!(h4.dir.path().join(IDENTITY_MARKER_FILE).exists());
            assert!(matches!(
                h4.custody.status().unwrap().record,
                IdentityRecordState::Unusable { .. }
            ));
            // Further signing on the old handle is refused immediately even if fault cleared.
            h4.backend.set_sign_fault(&storage4, SigningFault::None);
            assert!(installed.loaded.signer.sign(b"after-invalidation").is_err());
        }

        // 5. Software seed file corruption and pin mismatch at load.
        let h5 = Harness::new(false);
        let prepared = h5
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: None,
            })
            .unwrap();
        let verified = h5.custody.verify(prepared).unwrap();
        let installed = h5.custody.install(verified, InstallMode::FirstUse).unwrap();
        let seed_name = installed
            .loaded
            .marker
            .marker
            .storage
            .file_name()
            .unwrap()
            .to_owned();
        let seed_path = h5.dir.path().join(&seed_name);

        // Wrong 32-byte seed -> FingerprintMismatch.
        fs::write(&seed_path, [0x42u8; ML_DSA_SEED_LEN]).unwrap();
        let fresh5 = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h5.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: false,
            backend: h5.backend.clone(),
            clock: Arc::new(h5.clock.clone()),
            challenges: Arc::new(h5.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        match fresh5.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(
                    p.permanent_cause,
                    Some(PermanentLossCause::FingerprintMismatch)
                );
            }
            other => panic!("expected FingerprintMismatch, got {other:?}"),
        }

        // Truncated seed -> CorruptMaterial.
        fs::write(&seed_path, [0x01u8; 7]).unwrap();
        match fresh5.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.permanent_cause, Some(PermanentLossCause::CorruptMaterial));
            }
            other => panic!("expected CorruptMaterial, got {other:?}"),
        }

        // Missing seed -> RemediationOnly (not permanent loss, marker preserved).
        fs::remove_file(&seed_path).unwrap();
        match fresh5.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::RemediationOnly);
            }
            other => panic!("expected RemediationOnly, got {other:?}"),
        }
        assert!(h5.dir.path().join(IDENTITY_MARKER_FILE).exists());
    }

    #[test]
    fn failing_replacement_at_prepare_verify_or_install_leaves_current_state_intact() {
        let fail_next_marker = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fail_next_marker);
        let writer: AtomicFileWriter = Arc::new(move |path, bytes| {
            if path.file_name().and_then(|n| n.to_str()) == Some(IDENTITY_MARKER_FILE)
                && flag.load(Ordering::SeqCst)
            {
                anyhow::bail!("simulated disk failure during replacement install");
            }
            replace_private_file(path, bytes)
        });
        let h = Harness::with_writer(true, writer);

        // Install initial software-file identity and record a software consent + dismissed upgrade.
        let init_prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: Some(SoftwareFallbackTier::File),
            })
            .unwrap();
        let init_ver = h.custody.verify(init_prep).unwrap();
        let initial = h.custody.install(init_ver, InstallMode::FirstUse).unwrap();
        let orig_fp = initial.loaded.fingerprint();
        let orig_gen = initial.loaded.generation;
        let orig_marker_bytes = fs::read(h.dir.path().join(IDENTITY_MARKER_FILE)).unwrap();
        let orig_seed_path = h
            .dir
            .path()
            .join(initial.loaded.marker.marker.storage.file_name().unwrap());

        // 1. Replacement fails at prepare -> current state intact.
        h.backend.state().fail_create = Some(BackendError::Blocked {
            cause: CustodyBlockCause::Busy,
            detail: "TPM busy".to_owned(),
            remediation: "Try again.".to_owned(),
        });
        assert!(
            h.custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .is_err()
        );
        h.backend.state().fail_create = None;
        assert_eq!(h.custody.generation(), orig_gen);
        assert_eq!(
            fs::read(h.dir.path().join(IDENTITY_MARKER_FILE)).unwrap(),
            orig_marker_bytes
        );
        assert!(initial.loaded.signer.sign(b"after-failed-prepare").is_ok());

        // 2. Replacement fails at verify (bad signature) -> orphan cleaned up, current state intact.
        h.backend.state().create_initial_fault = SigningFault::BadSignature;
        let bad_prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        assert_eq!(h.backend.live_key_count(), 1);
        assert!(h.custody.verify(bad_prep).is_err());
        assert_eq!(
            h.backend.live_key_count(),
            0,
            "failed verify must clean up orphan external key"
        );
        h.backend.state().create_initial_fault = SigningFault::None;
        assert_eq!(h.custody.generation(), orig_gen);
        assert!(initial.loaded.signer.sign(b"after-failed-verify").is_ok());

        // 3. Replacement fails at install (disk failure) -> new seed/key cleaned up, current state intact.
        let good_prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: None,
            })
            .unwrap();
        let new_seed_name = good_prep.marker().storage.file_name().unwrap().to_owned();
        let good_ver = h.custody.verify(good_prep).unwrap();
        fail_next_marker.store(true, Ordering::SeqCst);
        assert!(h.custody.install(good_ver, InstallMode::Replace).is_err());
        fail_next_marker.store(false, Ordering::SeqCst);
        assert!(
            !h.dir.path().join(&new_seed_name).exists(),
            "orphaned replacement seed file must be removed"
        );
        assert!(
            orig_seed_path.exists(),
            "original seed file must stay intact"
        );
        assert_eq!(
            fs::read(h.dir.path().join(IDENTITY_MARKER_FILE)).unwrap(),
            orig_marker_bytes
        );
        assert_eq!(h.custody.generation(), orig_gen);
        assert!(initial.loaded.signer.sign(b"after-failed-install").is_ok());

        // 4. Successful replacement -> new identity active, old seed removed, consent preserved,
        // upgrade dismissals cleared.
        h.custody
            .dismiss_upgrade_notice(&orig_fp, IdentityKind::HybridMlDsa65EcdsaP256Sha512)
            .unwrap();
        let hw_prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let hw_ver = h.custody.verify(hw_prep).unwrap();
        let replaced = h.custody.install(hw_ver, InstallMode::Replace).unwrap();
        assert_eq!(replaced.replaced_fingerprint, Some(orig_fp));
        assert_ne!(replaced.loaded.fingerprint(), orig_fp);
        assert_eq!(replaced.loaded.generation, orig_gen + 1);
        assert!(
            !orig_seed_path.exists(),
            "replaced old seed file must be cleaned up"
        );
        let policy = PqIdentityPolicy::read(h.dir.path()).unwrap();
        assert!(
            policy.allows_software(SoftwareFallbackTier::File),
            "per-tier consent must persist through replacement"
        );
        assert!(
            policy.dismissed_upgrades.is_empty(),
            "old upgrade dismissals must clear on replacement"
        );
    }

    #[test]
    fn voluntary_upgrade_offer_tracks_dismissal_per_fingerprint_and_strongest_upgrade() {
        let h = Harness::new(true);
        let prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: Some(SoftwareFallbackTier::File),
            })
            .unwrap();
        let ver = h.custody.verify(prep).unwrap();
        let installed = h.custody.install(ver, InstallMode::FirstUse).unwrap();
        let fp = installed.loaded.fingerprint();

        // Only Hybrid available initially.
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 87"),
        );
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa65,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 65"),
        );
        h.backend.set_probe(
            ProbeTarget::Hybrid,
            available("the Secure Enclave and login keychain"),
        );

        let ProbeOutcome::Completed(hybrid_report) = h.custody.probe_for_upgrade(
            IdentityKind::SoftwareMlDsa87,
            &ProbeCancellation::new(),
            &mut |_| {},
        ) else {
            panic!("expected Completed");
        };
        let offer = h
            .custody
            .status()
            .unwrap()
            .upgrade_offer(&hybrid_report)
            .expect("upgrade offer for hybrid");
        assert_eq!(
            offer.best_available,
            IdentityKind::HybridMlDsa65EcdsaP256Sha512
        );
        assert!(!offer.dismissed);
        assert_lowercase_domain_terms(offer.cost_explanation);

        // Dismiss Hybrid offer.
        h.custody
            .dismiss_upgrade_notice(&fp, IdentityKind::HybridMlDsa65EcdsaP256Sha512)
            .unwrap();
        let offer = h
            .custody
            .status()
            .unwrap()
            .upgrade_offer(&hybrid_report)
            .unwrap();
        assert!(offer.dismissed);

        // Later OS upgrade makes Hardware ML-DSA-87 available -> MUST NOT be suppressed!
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            available("the Secure Enclave"),
        );
        let ProbeOutcome::Completed(hw_report) = h.custody.probe_for_upgrade(
            IdentityKind::SoftwareMlDsa87,
            &ProbeCancellation::new(),
            &mut |_| {},
        ) else {
            panic!("expected Completed");
        };
        let hw_offer = h
            .custody
            .status()
            .unwrap()
            .upgrade_offer(&hw_report)
            .expect("hardware 87 upgrade offer");
        assert_eq!(hw_offer.best_available, IdentityKind::HardwareMlDsa87);
        assert!(!hw_offer.dismissed);
    }

    #[test]
    fn cross_platform_marker_and_os_downgrade_classify_conservatively() {
        let h = Harness::new(true);
        let prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let ver = h.custody.verify(prep).unwrap();
        let _ = h.custody.install(ver, InstallMode::FirstUse).unwrap();

        // Cross-platform marker -> ConfirmedPermanentLoss(PlatformMismatch).
        h.backend.state().supported_platform_override = Some(false);
        let fresh = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        match fresh.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::ConfirmedPermanentLoss);
                assert_eq!(
                    p.permanent_cause,
                    Some(PermanentLossCause::PlatformMismatch)
                );
            }
            other => panic!("expected PlatformMismatch, got {other:?}"),
        }

        // OS downgrade losing support -> RemediationOnly(OsSupportLost), NOT permanent loss!
        h.backend.state().supported_platform_override = Some(true);
        h.backend.state().fail_open = Some(BackendError::Unsupported {
            detail: "macOS version no longer supports Secure Enclave ML-DSA-87".to_owned(),
        });
        match fresh.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::RemediationOnly);
                assert_eq!(p.block_cause, Some(CustodyBlockCause::OsSupportLost));
            }
            other => panic!("expected RemediationOnly(OsSupportLost), got {other:?}"),
        }
    }

    #[test]
    fn interactive_chooser_defaults_match_spec_for_hybrid_and_software_only() {
        let h = Harness::new(true);
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "older macOS"),
        );
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa65,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "older macOS"),
        );
        h.backend.set_probe(
            ProbeTarget::Hybrid,
            available("the Secure Enclave and login keychain"),
        );
        h.backend
            .set_probe(ProbeTarget::SoftwareSystem, available("the login keychain"));

        let interactive = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };
        let ProbeOutcome::Completed(report) =
            h.custody
                .probe(&interactive, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        let SelectionDecision::Chooser(chooser) =
            report.evaluate(&interactive, &PqIdentityPolicy::default())
        else {
            panic!("expected Chooser");
        };
        assert_eq!(chooser.heading, "This machine's identity");
        assert_eq!(chooser.options[0].target, SelectedTarget::Hybrid);
        assert!(chooser.options[0].preselected);
        assert_eq!(chooser.options[0].warning, None);
        assert_eq!(
            chooser.software_prompt.unwrap().default_action,
            SoftwareDefaultAction::Cancel
        );

        // Software alone: defaults to Accept.
        h.backend.set_probe(
            ProbeTarget::Hybrid,
            unsupported(UnsupportedReason::NoHardware, "no Secure Enclave"),
        );
        let ProbeOutcome::Completed(sw_report) =
            h.custody
                .probe(&interactive, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        let SelectionDecision::Chooser(sw_chooser) =
            sw_report.evaluate(&interactive, &PqIdentityPolicy::default())
        else {
            panic!("expected Chooser for software only");
        };
        assert_eq!(
            sw_chooser.software_prompt.unwrap().default_action,
            SoftwareDefaultAction::Accept
        );
    }

    #[test]
    fn explicit_invalidate_discard_prepared_fixable_unlock_and_production_wiring() {
        let h = Harness::new(true);

        // discard_prepared closes handle BEFORE deleting external item.
        let prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        assert_eq!(prep.kind(), IdentityKind::HardwareMlDsa87);
        let _ = prep.fingerprint();
        assert_eq!(h.backend.live_key_count(), 1);
        h.custody.discard_prepared(prep);
        assert_eq!(h.backend.live_key_count(), 0);
        assert_eq!(h.backend.state().deleted_while_open, 0);

        // Explicit invalidate immediately discards loaded identity and emits persistent state.
        let prep2 = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let ver2 = h.custody.verify(prep2).unwrap();
        assert_eq!(ver2.kind(), IdentityKind::HybridMlDsa65EcdsaP256Sha512);
        assert_eq!(
            expected_apple_envelope_algorithm(ver2.kind(), &ver2.marker().storage),
            Some(AppleEnvelopeAlgorithm::P256)
        );
        let installed = h.custody.install(ver2, InstallMode::FirstUse).unwrap();
        let new_gen = h.custody.invalidate(InvalidationReason {
            cause: PermanentLossCause::HardwareRefusal,
            detail: "explicitly invalidated".to_owned(),
        });
        assert_eq!(new_gen, installed.loaded.generation + 1);
        assert!(installed.loaded.signer.sign(b"blocked").is_err());

        // Locked keychain/store on load classifies as FixableUnlock (not ConfirmedPermanentLoss).
        h.backend.state().fail_open = Some(BackendError::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: "login keychain is locked".to_owned(),
            remediation: "Run `security unlock-keychain` and try again.".to_owned(),
        });
        match h.custody.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::FixableUnlock);
                assert_eq!(p.block_cause, Some(CustodyBlockCause::StoreLocked));
            }
            other => panic!("expected FixableUnlock, got {other:?}"),
        }

        // Production clock, OS challenge source, and config constructor work cleanly.
        let os_challenges = OsChallengeSource;
        let c1 = os_challenges.next_challenge().unwrap();
        let c2 = os_challenges.next_challenge().unwrap();
        assert_ne!(c1, c2);
        let clock = SystemClock::new();
        let _ = clock.now();
        let prod_cfg =
            IdentityCustodyConfig::new(h.dir.path().to_owned(), "prod", true, h.backend.clone());
        let prod_custody = IdentityCustody::new(prod_cfg);
        assert!(matches!(
            prod_custody.status().unwrap().record,
            IdentityRecordState::Present(_)
        ));
    }

    #[test]
    fn hardware_87_and_software_system_component_loss_and_override_invariants() {
        // 1. Hardware ML-DSA-87 loss at load & during signing, and existing identity untouched
        // by explicit `--identity software` + `SHAMAN_IDENTITY_STORE=file`.
        let h = Harness::new(true);
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            available("the Secure Enclave"),
        );
        // Debug build WITH explicit `--identity hardware` exercises hardware!
        let debug_hw = IdentityControls {
            build: IdentityBuildKind::Debug,
            strategy: Some(StrategyControl::Hardware),
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(hw_report) =
            h.custody
                .probe(&debug_hw, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        let SelectionDecision::Ready { target, .. } =
            hw_report.evaluate(&debug_hw, &PqIdentityPolicy::default())
        else {
            panic!("expected Ready(HardwareMlDsa87)");
        };
        assert_eq!(target, SelectedTarget::HardwareMlDsa87);

        let prep = h
            .custody
            .prepare(PrepareRequest {
                target,
                grants_consent: None,
            })
            .unwrap();
        let ver = h.custody.verify(prep).unwrap();
        let installed = h.custody.install(ver, InstallMode::FirstUse).unwrap();
        let hw_storage = installed.loaded.marker.marker.storage.clone();
        let hw_fp = installed.loaded.fingerprint();

        // Attempting FirstUse with software file must refuse and leave existing hardware identity intact.
        let sw_prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: Some(SoftwareFallbackTier::File),
            })
            .unwrap();
        let sw_ver = h.custody.verify(sw_prep).unwrap();
        assert!(matches!(
            h.custody.install(sw_ver, InstallMode::FirstUse),
            Err(CustodyFailure::AlreadyExists { .. })
        ));
        assert_eq!(h.custody.load().unwrap().fingerprint(), hw_fp);

        // Permanent signing failure on Hardware ML-DSA-87 immediately invalidates it.
        h.backend
            .set_sign_fault(&hw_storage, SigningFault::PermanentHardware);
        assert!(
            installed
                .loaded
                .signer
                .sign(b"hw87-boom")
                .unwrap_err()
                .is_permanent()
        );
        assert!(matches!(
            h.custody.status().unwrap().record,
            IdentityRecordState::Unusable { .. }
        ));

        // 2. Software System store item loss at load and permanent signing failure.
        let h2 = Harness::new(true);
        let prep2 = h2
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::System),
                grants_consent: Some(SoftwareFallbackTier::System),
            })
            .unwrap();
        let ver2 = h2.custody.verify(prep2).unwrap();
        let installed2 = h2.custody.install(ver2, InstallMode::FirstUse).unwrap();
        let sys_storage = installed2.loaded.marker.marker.storage.clone();

        // Permanent signing failure on Software System store invalidates the loaded identity.
        h2.backend
            .set_sign_fault(&sys_storage, SigningFault::PermanentSoftware);
        assert!(
            installed2
                .loaded
                .signer
                .sign(b"sys-boom")
                .unwrap_err()
                .is_permanent()
        );
        assert!(matches!(
            h2.custody.status().unwrap().record,
            IdentityRecordState::Unusable { .. }
        ));

        // Erased item in Software System store fails closed at load with KeyErased.
        h2.backend.delete_external(&sys_storage).unwrap();
        match h2.custody.load().err().unwrap() {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::ConfirmedPermanentLoss);
                assert_eq!(p.permanent_cause, Some(PermanentLossCause::KeyErased));
            }
            other => panic!("expected ConfirmedPermanentLoss(KeyErased), got {other:?}"),
        }
    }

    #[test]
    fn single_slow_probe_emits_2s_and_8s_milestones_and_honours_in_flight_cancel() {
        // 1. Single slow probe advances through 2s -> 8s -> 10s timeout in-flight.
        let h = Harness::new(true);
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            available("the Secure Enclave"),
        );
        h.backend.state().probe_step_ticks.insert(
            ProbeTarget::HardwareMlDsa87,
            vec![
                Duration::from_secs(2),
                Duration::from_secs(6),
                Duration::from_secs(2),
            ],
        );

        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };
        let mut updates = Vec::new();
        let outcome = h
            .custody
            .probe(&controls, &ProbeCancellation::new(), &mut |p| {
                updates.push(p)
            });
        let ProbeOutcome::Completed(report) = outcome else {
            panic!("expected Completed(TimedOut)");
        };
        assert!(report.timed_out);
        assert!(
            updates
                .iter()
                .any(|p| p.wait_stage == ProbeWaitStage::SlowWait)
        );
        assert!(
            updates
                .iter()
                .any(|p| p.wait_stage == ProbeWaitStage::ExtendedWait)
        );
        assert_eq!(
            h.backend.state().probe_calls.len(),
            1,
            "single slow probe must time out without descending to weaker targets"
        );

        // 2. Single slow probe cancelled in-flight right after 8s ExtendedWait.
        let h2 = Harness::new(true);
        let cancel = ProbeCancellation::new();
        h2.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            available("the Secure Enclave"),
        );
        h2.backend.state().probe_step_ticks.insert(
            ProbeTarget::HardwareMlDsa87,
            vec![
                Duration::from_secs(2),
                Duration::from_secs(6),
                Duration::from_secs(1),
            ],
        );
        h2.backend.state().probe_cancel_at_tick =
            Some((ProbeTarget::HardwareMlDsa87, 2, cancel.clone()));

        let mut cancel_updates = Vec::new();
        let outcome = h2
            .custody
            .probe(&controls, &cancel, &mut |p| cancel_updates.push(p));
        match outcome {
            ProbeOutcome::Cancelled { report, .. } => {
                assert!(report.cancelled);
                assert!(
                    cancel_updates
                        .iter()
                        .any(|p| p.wait_stage == ProbeWaitStage::SlowWait)
                );
                assert!(
                    cancel_updates
                        .iter()
                        .any(|p| p.wait_stage == ProbeWaitStage::ExtendedWait)
                );
            }
            other => panic!("expected Cancelled in-flight, got {other:?}"),
        }
    }

    #[test]
    fn cold_load_permanent_failure_marks_status_unusable_and_broadcasts_invalidation() {
        let h = Harness::new(true);
        let prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let ver = h.custody.verify(prep).unwrap();
        let installed = h.custody.install(ver, InstallMode::FirstUse).unwrap();
        let storage = installed.loaded.marker.marker.storage.clone();

        // Simulate restart with a fresh IdentityCustody instance and erased key.
        h.backend.delete_external(&storage).unwrap();
        let fresh = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        let mut rx = fresh.invalidations();

        assert!(matches!(
            fresh.load(),
            Err(CustodyFailure::Problem(CustodyProblem {
                disposition: RecoveryDisposition::ConfirmedPermanentLoss,
                permanent_cause: Some(PermanentLossCause::KeyErased),
                ..
            }))
        ));
        let inv = rx
            .borrow_and_update()
            .clone()
            .expect("cold permanent load failure must broadcast invalidation");
        assert_eq!(inv.fingerprint, Some(installed.loaded.fingerprint()));
        assert!(matches!(
            fresh.status().unwrap().record,
            IdentityRecordState::Unusable { .. }
        ));
    }

    #[test]
    fn concurrent_invalidation_during_load_is_preserved_and_not_clobbered() {
        let h = Harness::new(true);
        let prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let ver = h.custody.verify(prep).unwrap();
        let _ = h.custody.install(ver, InstallMode::FirstUse).unwrap();

        // Fresh custody instance; during `backend.open()`, simulate an external `invalidate()`.
        let fresh = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        let fresh_for_hook = fresh.clone();
        h.backend.state().on_open_hook = Some(Arc::new(move || {
            fresh_for_hook.invalidate(InvalidationReason {
                cause: PermanentLossCause::HardwareRefusal,
                detail: "concurrent invalidation during load".to_owned(),
            });
        }));

        match fresh
            .load()
            .err()
            .expect("load must preserve concurrent invalidation")
        {
            CustodyFailure::Problem(p) => {
                assert_eq!(p.disposition, RecoveryDisposition::ConfirmedPermanentLoss);
                assert_eq!(p.permanent_cause, Some(PermanentLossCause::HardwareRefusal));
            }
            other => panic!("expected HardwareRefusal, got {other:?}"),
        }
        assert!(matches!(
            fresh.status().unwrap().record,
            IdentityRecordState::Unusable { .. }
        ));
    }

    #[test]
    fn replace_post_rename_durability_failure_clears_stale_cache_and_consent_write_failure_propagates()
     {
        // 1. Split-brain prevention on Replace when post-rename durability retry fails.
        let fail_after_rename = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fail_after_rename);
        let writer: AtomicFileWriter = Arc::new(move |path, bytes| {
            replace_private_file(path, bytes)?;
            if path.file_name().and_then(|n| n.to_str()) == Some(IDENTITY_MARKER_FILE)
                && flag.load(Ordering::SeqCst)
            {
                anyhow::bail!("simulated post-rename fsync failure on replace");
            }
            Ok(())
        });
        let h = Harness::with_writer(true, writer);
        let p1 = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let v1 = h.custody.verify(p1).unwrap();
        let first = h.custody.install(v1, InstallMode::FirstUse).unwrap();
        let first_fp = first.loaded.fingerprint();

        let p2 = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let v2 = h.custody.verify(p2).unwrap();
        let second_fp = v2.fingerprint();
        fail_after_rename.store(true, Ordering::SeqCst);
        assert!(matches!(
            h.custody.install(v2, InstallMode::Replace),
            Err(CustodyFailure::Persistence { .. })
        ));
        fail_after_rename.store(false, Ordering::SeqCst);

        // Stale first identity must NOT be served from cache; next load picks up second_fp!
        assert!(first.loaded.signer.sign(b"stale").is_err());
        let reloaded = h.custody.load().unwrap();
        assert_eq!(reloaded.fingerprint(), second_fp);
        assert_ne!(reloaded.fingerprint(), first_fp);

        // 2. Failing policy write when `grants_consent` is Some must propagate Persistence error.
        let fail_policy: AtomicFileWriter = Arc::new(|path, bytes| {
            if path.file_name().and_then(|n| n.to_str()) == Some("server-identity-policy.json") {
                anyhow::bail!("simulated policy disk failure");
            }
            replace_private_file(path, bytes)
        });
        let h2 = Harness::with_writer(true, fail_policy);
        let prep = h2
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: Some(SoftwareFallbackTier::File),
            })
            .unwrap();
        let ver = h2.custody.verify(prep).unwrap();
        assert!(matches!(
            h2.custody.install(ver, InstallMode::FirstUse),
            Err(CustodyFailure::Persistence { .. })
        ));
    }

    #[test]
    fn probe_summaries_override_warnings_and_user_strings_are_well_formed() {
        let h = Harness::new(true);

        // 1. `probe_for_upgrade(HardwareMlDsa87)` does not emit the owner-only file message.
        let ProbeOutcome::Completed(report) = h.custody.probe_for_upgrade(
            IdentityKind::HardwareMlDsa87,
            &ProbeCancellation::new(),
            &mut |_| {},
        ) else {
            panic!("expected Completed");
        };
        assert!(
            report
                .folded_summary
                .contains("strongest identity protection"),
            "{}",
            report.folded_summary
        );
        assert!(!report.folded_summary.contains("owner-only file"));

        // 2. Partial timeout on secondary SoftwareSystem probe keeps Hybrid in folded_summary.
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa87,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 87"),
        );
        h.backend.set_probe(
            ProbeTarget::HardwareMlDsa65,
            unsupported(UnsupportedReason::AlgorithmUnsupported, "no 65"),
        );
        h.backend.set_probe(
            ProbeTarget::Hybrid,
            available("the Secure Enclave and login keychain"),
        );
        h.backend.set_probe(
            ProbeTarget::SoftwareSystem,
            CapabilityProbeResult::TimedOut {
                detail: "keychain probe timed out".to_owned(),
            },
        );
        let interactive = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };
        let ProbeOutcome::Completed(partial) =
            h.custody
                .probe(&interactive, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        assert!(
            partial.folded_summary.contains("Hybrid"),
            "folded summary should report available primary Hybrid: {}",
            partial.folded_summary
        );

        // 3. Explicit `--identity hybrid` and `--identity software` via `probe()` -> `evaluate()`
        // both emit non-None override warnings on release builds.
        let explicit_hybrid = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Hybrid),
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(hyb_report) =
            h.custody
                .probe(&explicit_hybrid, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        match hyb_report.evaluate(&explicit_hybrid, &PqIdentityPolicy::default()) {
            SelectionDecision::Ready {
                target: SelectedTarget::Hybrid,
                warning,
                ..
            } => {
                let w = warning.expect("explicit --identity hybrid must warn");
                assert!(w.contains("--identity hybrid"), "{w}");
            }
            other => panic!("expected Ready(Hybrid) with warning, got {other:?}"),
        }

        let explicit_sw = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Software),
            software_store: Some(SoftwareStoreControl::File),
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(sw_report) =
            h.custody
                .probe(&explicit_sw, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected Completed");
        };
        match sw_report.evaluate(&explicit_sw, &PqIdentityPolicy::default()) {
            SelectionDecision::Ready {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                warning,
                ..
            } => {
                let w = warning.expect("explicit --identity software must warn");
                assert!(w.contains("--identity software"), "{w}");
                assert!(!w.contains("in In "), "{w}");
                assert!(!w.contains("alone alone"), "{w}");
            }
            other => panic!("expected Ready(Software(File)) with warning, got {other:?}"),
        }

        // 4. Software status warning and platform mismatch strings contain no garbled grammar.
        let prep = h
            .custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::System),
                grants_consent: Some(SoftwareFallbackTier::System),
            })
            .unwrap();
        let ver = h.custody.verify(prep).unwrap();
        let _ = h.custody.install(ver, InstallMode::FirstUse).unwrap();
        match h.custody.status().unwrap().record {
            IdentityRecordState::Present(summary) => {
                let warn = summary.software_warning.expect("software warning");
                assert!(!warn.contains("in In "), "{warn}");
                assert!(!warn.contains("alone alone"), "{warn}");
                assert!(
                    warn.contains("Keys kept in the login keychain alone"),
                    "{warn}"
                );
            }
            other => panic!("expected Present, got {other:?}"),
        }

        // 5. Future storage.kind on disk reports Unsupported (preserving saved state) on both
        // status() and load().
        let future_marker = format!(
            r#"{{ "format": 1, "strategy": "hardware", "algorithm": "ml_dsa_87", "fingerprint": "{}", "storage": {{ "kind": "linux_tpm_ml_dsa", "handle": "0x81000001" }} }}"#,
            Fingerprint::from_bytes([0x55; 32])
        );
        fs::write(h.dir.path().join(IDENTITY_MARKER_FILE), &future_marker).unwrap();
        let fresh = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: h.dir.path().to_owned(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: h.backend.clone(),
            clock: Arc::new(h.clock.clone()),
            challenges: Arc::new(h.challenges.clone()),
            write_file: Arc::new(replace_private_file),
        });
        assert!(matches!(
            fresh.status().unwrap().record,
            IdentityRecordState::Unsupported {
                message: UNKNOWN_IDENTITY_MESSAGE,
                ..
            }
        ));
        assert!(matches!(
            fresh.load(),
            Err(CustodyFailure::Problem(CustodyProblem {
                disposition: RecoveryDisposition::UnsupportedIdentity,
                ..
            }))
        ));
        assert_eq!(
            fs::read_to_string(h.dir.path().join(IDENTITY_MARKER_FILE)).unwrap(),
            future_marker
        );
    }
}
