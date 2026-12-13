//! Which store a Server keeps a new identity key in (ADRs 0050 and 0096):
//! hardware first on a release build, a file on a debug build or one Cargo
//! runs, or the one store `SHAMAN_IDENTITY_STORE` names. The stores
//! themselves are [`crate::secret_store`]'s, under
//! [`crate::secret_store::SecretNamespace::ServerIdentity`].

use std::{fmt, str::FromStr};

use shaman_identity::IdentityKind;

use super::identity_policy::{PqIdentityPolicy, SoftwareFallbackTier};
use crate::runtime::IdentityStoreChoice;

/// Which store a Server keeps a new identity key in, by what chose it, and
/// whether a key kept in the file is moved into the platform credential
/// store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// A release build, which keeps it in hardware where it can, and
    /// otherwise only in the software its machine's identity policy allows
    /// (ADR-0096).
    ReleaseBuild,
    /// A debug build, which keeps it in the file: every build is a program
    /// the platform credential store has never seen, and would ask its user
    /// about.
    DebugBuild,
    /// A release build Cargo runs — by `cargo run`, `cargo test` or `cargo
    /// nextest run` — which keeps it in the file as a debug build does: it
    /// too is a program the platform credential store has never seen, and a
    /// test's Server keeps nothing in the store of the machine it runs on.
    CargoRun,
    /// `SHAMAN_IDENTITY_STORE`, naming the one store whatever the build,
    /// and whether the build it chose for ships, as a release build Cargo
    /// does not run.
    Chosen {
        store: IdentityStoreChoice,
        shipped: bool,
    },
}

/// Where a [`Selection`] keeps a new identity key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Creation {
    /// In this store alone: where it cannot keep the key, none is made.
    Only(IdentityStoreChoice),
    /// In hardware, and otherwise only in the software the machine's
    /// identity policy allows: never silently in software.
    HardwareFirst,
}

impl Selection {
    /// The selection of this build as it runs, where `chosen`, as
    /// `SHAMAN_IDENTITY_STORE` names a store, does not override it. Cargo sets
    /// `CARGO_MANIFEST_DIR` for whatever it runs, which those programs pass
    /// on to theirs, and a Shaman installed and run as it ships never has it.
    pub(crate) fn for_this_build(chosen: Option<IdentityStoreChoice>) -> Self {
        Self::for_build(
            cfg!(debug_assertions),
            std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
            chosen,
        )
    }

    /// The selection of a debug build, or a release one, run by Cargo or
    /// not, where `chosen`, as `SHAMAN_IDENTITY_STORE` names a store, does not
    /// override it.
    pub(crate) fn for_build(
        debug_build: bool,
        run_by_cargo: bool,
        chosen: Option<IdentityStoreChoice>,
    ) -> Self {
        match chosen {
            Some(store) => Self::Chosen {
                store,
                shipped: !debug_build && !run_by_cargo,
            },
            None if debug_build => Self::DebugBuild,
            None if run_by_cargo => Self::CargoRun,
            None => Self::ReleaseBuild,
        }
    }

    /// Where it keeps a new key.
    pub(crate) fn creation(self) -> Creation {
        match self {
            Self::ReleaseBuild => Creation::HardwareFirst,
            Self::DebugBuild | Self::CargoRun => Creation::Only(IdentityStoreChoice::File),
            Self::Chosen { store, .. } => Creation::Only(store),
        }
    }

    /// `SHAMAN_IDENTITY_STORE`'s choice of `store`, as a build Cargo runs,
    /// which every test is, makes it.
    #[cfg(test)]
    pub(crate) fn chosen(store: IdentityStoreChoice) -> Self {
        Self::Chosen {
            store,
            shipped: false,
        }
    }

    /// Whether a key kept in the file is moved into the platform credential
    /// store, where the machine's identity policy has not allowed the file:
    /// a release build's is, as is one `SHAMAN_IDENTITY_STORE=system` names
    /// that store for; a store `SHAMAN_IDENTITY_STORE` names is the only one
    /// it touches, and a debug build, or one Cargo runs, touches none.
    pub(crate) fn moves_file_into_store(self) -> bool {
        match self {
            Self::ReleaseBuild
            | Self::Chosen {
                store: IdentityStoreChoice::System,
                ..
            } => true,
            Self::DebugBuild
            | Self::CargoRun
            | Self::Chosen {
                store: IdentityStoreChoice::File | IdentityStoreChoice::Hardware,
                ..
            } => false,
        }
    }

    /// Whether its user chose software over the build's own choice, which
    /// the Log warns of.
    pub(crate) fn chose_software(self) -> bool {
        matches!(
            self,
            Self::Chosen {
                store: IdentityStoreChoice::System | IdentityStoreChoice::File,
                ..
            }
        )
    }

    /// Whether the Log warns that a key got from where software keeps it is
    /// not hardware-backed: wherever this build ships, whatever chose the
    /// store, as the notice its Clients raise is; a debug build, or one
    /// Cargo runs, keeps its key in software quietly.
    pub(crate) fn warns_of_software(self) -> bool {
        match self {
            Self::ReleaseBuild => true,
            Self::Chosen { shipped, .. } => shipped,
            Self::DebugBuild | Self::CargoRun => false,
        }
    }

    /// What the Log warns of a key got from where software keeps it, where
    /// [`Self::warns_of_software`] says it does: how to move it to hardware,
    /// or, where `SHAMAN_IDENTITY_STORE` chooses software, which would keep
    /// its replacement too, to unset that first.
    pub(crate) fn software_warning(self) -> Option<String> {
        if !self.warns_of_software() {
            return None;
        }
        const MOVES: &str = "where this machine's hardware can keep it, Move to hardware in \
                             /serve, or `shaman server identity rotate --yes`, moves it there";
        Some(match self {
            Self::Chosen {
                store: store @ (IdentityStoreChoice::System | IdentityStoreChoice::File),
                ..
            } => format!(
                "Server identity key is kept in software, not hardware-backed, as \
                 SHAMAN_IDENTITY_STORE={store} chooses: unset SHAMAN_IDENTITY_STORE, and then, \
                 {MOVES}"
            ),
            _ => format!("Server identity key is kept in software, not hardware-backed: {MOVES}"),
        })
    }

    /// Why a key the file keeps is moved into the platform credential store,
    /// or stays in the file, as [`Self::moves_file_into_store`] says, as the
    /// Log says.
    pub(crate) fn why_for_key_file(self) -> String {
        match self {
            Self::ReleaseBuild => {
                "release builds keep a key already kept in software there rather than in a file"
                    .to_owned()
            }
            Self::Chosen {
                store: IdentityStoreChoice::Hardware,
                ..
            } => "SHAMAN_IDENTITY_STORE=hardware names the store a new key is kept in, and moves \
                  no key already kept"
                .to_owned(),
            _ => self.why(),
        }
    }

    /// Why a new key is kept where it selects, as the Log says: for a
    /// release build, in hardware first.
    pub(crate) fn why(self) -> String {
        match self {
            Self::ReleaseBuild => "release builds keep it in hardware where they can".to_owned(),
            Self::DebugBuild => {
                "debug builds keep it there unless SHAMAN_IDENTITY_STORE=system".to_owned()
            }
            Self::CargoRun => {
                "builds Cargo runs keep it there unless SHAMAN_IDENTITY_STORE=system".to_owned()
            }
            Self::Chosen { store, .. } => format!("SHAMAN_IDENTITY_STORE={store} keeps it there"),
        }
    }
}

/// Distinct CLI exit status returned when an unattended command or startup
/// requires software-only identity storage without recorded tier consent
/// (Spec #1130, #1118).
///
/// Staged behind internal interfaces until cutover (#1146).
#[allow(dead_code)]
pub(crate) const IDENTITY_CONSENT_REQUIRED_EXIT_CODE: u8 = 6;

/// Explicit strategy requested via `--identity hardware|hybrid|software`
/// (ADR-0116, #1118).
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StrategyControl {
    /// Require hardware ML-DSA (preferring ML-DSA-87 over ML-DSA-65).
    Hardware,
    /// Require hybrid P-256 (hardware) + ML-DSA-65 (software platform store / TPM-sealed).
    Hybrid,
    /// Require software-only ML-DSA-87 (platform store by default).
    Software,
}

impl fmt::Display for StrategyControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Hardware => "hardware",
            Self::Hybrid => "hybrid",
            Self::Software => "software",
        })
    }
}

impl FromStr for StrategyControl {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "hardware" => Ok(Self::Hardware),
            "hybrid" => Ok(Self::Hybrid),
            "software" => Ok(Self::Software),
            other => Err(anyhow::anyhow!(
                "`--identity` accepts `hardware`, `hybrid` or `software`, not {other:?}"
            )),
        }
    }
}

/// Software-only storage location selected via `SHAMAN_IDENTITY_STORE=system|file`
/// (ADR-0116, #1118).
///
/// The old `hardware` spelling is removed: `SHAMAN_IDENTITY_STORE` controls
/// software-only storage alone and grants no consent on its own.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SoftwareStoreControl {
    /// Platform credential store (login keychain, Software KSP/DPAPI, Secret Service).
    System,
    /// Owner-only plaintext seed file in the data directory.
    File,
}

#[allow(dead_code)]
impl SoftwareStoreControl {
    /// Converts into the matching [`SoftwareFallbackTier`].
    pub(crate) const fn tier(self) -> SoftwareFallbackTier {
        match self {
            Self::System => SoftwareFallbackTier::System,
            Self::File => SoftwareFallbackTier::File,
        }
    }
}

impl fmt::Display for SoftwareStoreControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::System => "system",
            Self::File => "file",
        })
    }
}

impl FromStr for SoftwareStoreControl {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "system" => Ok(Self::System),
            "file" => Ok(Self::File),
            "hardware" => Err(anyhow::anyhow!(
                "SHAMAN_IDENTITY_STORE accepts only `system` or `file` (not `hardware`); use \
                 `--identity hardware` to request hardware storage"
            )),
            other => Err(anyhow::anyhow!(
                "SHAMAN_IDENTITY_STORE accepts only `system` or `file`, not {other:?}"
            )),
        }
    }
}

/// Build profile classification governing release vs debug/Cargo-run identity defaults.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdentityBuildKind {
    /// Shipped release binary: probes hardware -> hybrid -> consented software.
    Release,
    /// Debug binary: quietly defaults to software ML-DSA-87 in an owner-only file.
    Debug,
    /// Binary launched by Cargo (`CARGO_MANIFEST_DIR` set): quietly defaults to
    /// software ML-DSA-87 in an owner-only file so tests stay hardware-independent.
    CargoRun,
}

#[allow(dead_code)]
impl IdentityBuildKind {
    /// Detects the build kind for the currently running binary.
    pub(crate) fn for_this_build() -> Self {
        Self::for_build(
            cfg!(debug_assertions),
            std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        )
    }

    /// Explicit constructor for deterministic tests.
    pub(crate) const fn for_build(debug_build: bool, run_by_cargo: bool) -> Self {
        if debug_build {
            Self::Debug
        } else if run_by_cargo {
            Self::CargoRun
        } else {
            Self::Release
        }
    }

    /// Whether this build is a shipped release binary.
    pub(crate) const fn is_release(self) -> bool {
        matches!(self, Self::Release)
    }
}

/// Whether a human is present at an interactive chooser or the operation is unattended.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InteractionMode {
    /// Interactive terminal or TUI overlay.
    Interactive,
    /// Non-interactive CLI command or unattended server startup.
    Unattended,
}

/// Effective controls governing first-use or replacement identity selection.
///
/// Neither `--identity` nor `SHAMAN_IDENTITY_STORE` alters an existing working identity.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IdentityControls {
    pub(crate) build: IdentityBuildKind,
    /// Explicit `--identity hardware|hybrid|software`, if provided.
    pub(crate) strategy: Option<StrategyControl>,
    /// Explicit `SHAMAN_IDENTITY_STORE=system|file`, if set.
    pub(crate) software_store: Option<SoftwareStoreControl>,
    pub(crate) interaction: InteractionMode,
}

#[allow(dead_code)]
impl IdentityControls {
    /// Constructs controls for the running binary.
    pub(crate) fn for_this_build(
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
        interaction: InteractionMode,
    ) -> Self {
        Self {
            build: IdentityBuildKind::for_this_build(),
            strategy,
            software_store,
            interaction,
        }
    }

    /// True when a debug or Cargo-run build uses its quiet software-file default
    /// without an explicit `--identity` override.
    pub(crate) const fn is_debug_or_cargo_default(&self) -> bool {
        !self.build.is_release() && self.strategy.is_none()
    }

    /// True when software-only storage warrants a persistent protection warning.
    pub(crate) const fn warns_of_software(&self) -> bool {
        self.build.is_release()
    }

    /// Whether the explicit CLI arguments themselves grant new consent for `tier`.
    ///
    /// - `--identity software` alone consents to `System` (platform store) only.
    /// - New CLI consent to plaintext `File` storage requires BOTH
    ///   `--identity software` AND `SHAMAN_IDENTITY_STORE=file`.
    /// - `SHAMAN_IDENTITY_STORE` alone never grants consent.
    pub(crate) const fn cli_grants_consent(&self, tier: SoftwareFallbackTier) -> bool {
        matches!(
            (self.strategy, self.software_store, tier),
            (
                Some(StrategyControl::Software),
                None | Some(SoftwareStoreControl::System),
                SoftwareFallbackTier::System,
            ) | (
                Some(StrategyControl::Software),
                Some(SoftwareStoreControl::File),
                SoftwareFallbackTier::File,
            )
        )
    }
}

/// Concrete target selected for key creation (either hardware, hybrid, or a
/// specific software storage tier).
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SelectedTarget {
    HardwareMlDsa87,
    HardwareMlDsa65,
    Hybrid,
    Software(SoftwareFallbackTier),
}

#[allow(dead_code)]
impl SelectedTarget {
    /// Canonical [`IdentityKind`] produced by creating this target.
    pub(crate) const fn kind(self) -> IdentityKind {
        match self {
            Self::HardwareMlDsa87 => IdentityKind::HardwareMlDsa87,
            Self::HardwareMlDsa65 => IdentityKind::HardwareMlDsa65,
            Self::Hybrid => IdentityKind::HybridMlDsa65EcdsaP256Sha512,
            Self::Software(_) => IdentityKind::SoftwareMlDsa87,
        }
    }

    /// Software storage tier if this target is software-only.
    pub(crate) const fn software_tier(self) -> Option<SoftwareFallbackTier> {
        match self {
            Self::Software(tier) => Some(tier),
            Self::HardwareMlDsa87 | Self::HardwareMlDsa65 | Self::Hybrid => None,
        }
    }
}

/// Capability slot probed during lazy first-use discovery.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ProbeTarget {
    HardwareMlDsa87,
    HardwareMlDsa65,
    Hybrid,
    SoftwareSystem,
}

#[allow(dead_code)]
impl ProbeTarget {
    /// Short human-readable label for progress checklists.
    pub(crate) const fn checklist_label(self) -> &'static str {
        match self {
            Self::HardwareMlDsa87 => "Hardware ML-DSA-87",
            Self::HardwareMlDsa65 => "Hardware ML-DSA-65",
            Self::Hybrid => "Hybrid (hardware P-256 with ML-DSA-65)",
            Self::SoftwareSystem => "Platform credential store (ML-DSA-87)",
        }
    }
}

/// Confirmed reason a capability is not supported on this machine.
///
/// Only a confirmed unsupported outcome justifies automatic descent to a
/// weaker capability in table order.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum UnsupportedReason {
    /// Platform has no hardware security chip (e.g., Intel Mac, VM without TPM, WSL2).
    NoHardware,
    /// Hardware exists, but the OS version or chip does not support this algorithm
    /// (e.g., pre-macOS 26 Secure Enclave, TPM without ML-DSA).
    AlgorithmUnsupported,
    /// Native TPM ML-DSA signing is intentionally deferred on this platform.
    DeferredPlatformSupport,
    /// No platform credential store is installed or available in this environment
    /// (e.g., headless Linux without Secret Service).
    NoPlatformStore,
}

/// Why a capability probe or key load is blocked without confirming lack of
/// support (locks, permissions, unknown/ambiguous errors, timeouts).
///
/// None of these justify automatic descent to a weaker strategy.
///
/// Staged behind internal interfaces until cutover (#1146).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CustodyBlockCause {
    /// Missing OS permissions to access hardware (e.g., `/dev/tpmrm0` `EACCES`/`EPERM`).
    PermissionDenied,
    /// Platform credential store or keychain is locked (`security unlock-keychain`, keyring locked).
    StoreLocked,
    /// Hardware asks for device unlock (`CryptoTokenKit -9`).
    HardwareAuthLocked,
    /// Windows network logon session cannot reach TPM (`ERROR_NO_SUCH_LOGON_SESSION`).
    NetworkLogon,
    /// Platform requires an interactive prompt (`NTE_SILENT_CONTEXT`).
    InteractivePromptRequired,
    /// TPM lockout after too many failed authorizations.
    TpmLockout,
    /// Hardware or store stayed busy.
    Busy,
    /// Temporarily missing hardware device (e.g., TPM hidden after BIOS/VM change).
    TemporarilyMissingDevice,
    /// OS downgrade or update removed support for a previously created algorithm.
    OsSupportLost,
    /// Probe or backend returned an ambiguous or unexpected error; support is unknown.
    UnknownSupport,
    /// Probe or backend exceeded its time budget.
    TimedOut,
    /// Explicit `--identity` or `SHAMAN_IDENTITY_STORE` requested a capability
    /// confirmed unsupported on this machine.
    ExplicitChoiceUnsupported,
    /// Transient driver, I/O, or store communication failure.
    Transient,
}

/// Outcome of probing one [`ProbeTarget`].
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CapabilityProbeResult {
    /// Verified available (including fresh local challenge verification where applicable).
    Available {
        /// Actual storage label, e.g., `"the Secure Enclave"`, `"the TPM and Windows credential store"`.
        storage_label: String,
    },
    /// Confirmed unsupported on this machine; permits automatic descent.
    ConfirmedUnsupported {
        reason: UnsupportedReason,
        detail: String,
        remedy: Option<String>,
    },
    /// Blocked by lock, permissions, transient error, or unknown support; forbids automatic descent.
    Blocked {
        cause: CustodyBlockCause,
        detail: String,
        remediation: String,
    },
    /// Exceeded the 10-second total probe budget; forbids automatic descent.
    TimedOut { detail: String },
}

#[cfg_attr(not(test), allow(dead_code))]
impl CapabilityProbeResult {
    pub(crate) const fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    pub(crate) const fn is_confirmed_unsupported(&self) -> bool {
        matches!(self, Self::ConfirmedUnsupported { .. })
    }
}

/// Human-readable storage labels for this platform, supplied by the backend.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlatformStorageNames {
    pub(crate) hardware: String,
    pub(crate) hybrid: String,
    pub(crate) software_system: String,
    pub(crate) software_file: String,
}

impl Default for PlatformStorageNames {
    fn default() -> Self {
        Self {
            hardware: super::hardware::platform_hardware().to_owned(),
            hybrid: format!(
                "{} and {}",
                super::hardware::platform_hardware(),
                crate::secret_store::PLATFORM_STORE
            ),
            software_system: crate::secret_store::PLATFORM_STORE.to_owned(),
            software_file: "an owner-only file in the data directory".to_owned(),
        }
    }
}

/// Aggregated probed capability outcomes for one probe run.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProbedCapabilities {
    pub(crate) platform: PlatformStorageNames,
    pub(crate) hardware_87: Option<CapabilityProbeResult>,
    pub(crate) hardware_65: Option<CapabilityProbeResult>,
    pub(crate) hybrid: Option<CapabilityProbeResult>,
    pub(crate) software_system: Option<CapabilityProbeResult>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl ProbedCapabilities {
    /// Returns the probe result for `target`, if probed.
    pub(crate) fn get(&self, target: ProbeTarget) -> Option<&CapabilityProbeResult> {
        match target {
            ProbeTarget::HardwareMlDsa87 => self.hardware_87.as_ref(),
            ProbeTarget::HardwareMlDsa65 => self.hardware_65.as_ref(),
            ProbeTarget::Hybrid => self.hybrid.as_ref(),
            ProbeTarget::SoftwareSystem => self.software_system.as_ref(),
        }
    }

    /// Sets the probe result for `target`.
    pub(crate) fn set(&mut self, target: ProbeTarget, result: CapabilityProbeResult) {
        match target {
            ProbeTarget::HardwareMlDsa87 => self.hardware_87 = Some(result),
            ProbeTarget::HardwareMlDsa65 => self.hardware_65 = Some(result),
            ProbeTarget::Hybrid => self.hybrid = Some(result),
            ProbeTarget::SoftwareSystem => self.software_system = Some(result),
        }
    }

    /// Strongest available canonical identity kind confirmed by this probe, if any.
    pub(crate) fn strongest_available(&self) -> Option<IdentityKind> {
        if self
            .hardware_87
            .as_ref()
            .is_some_and(CapabilityProbeResult::is_available)
        {
            Some(IdentityKind::HardwareMlDsa87)
        } else if self
            .hardware_65
            .as_ref()
            .is_some_and(CapabilityProbeResult::is_available)
        {
            Some(IdentityKind::HardwareMlDsa65)
        } else if self
            .hybrid
            .as_ref()
            .is_some_and(CapabilityProbeResult::is_available)
        {
            Some(IdentityKind::HybridMlDsa65EcdsaP256Sha512)
        } else if self
            .software_system
            .as_ref()
            .is_some_and(|r| r.is_available() || r.is_confirmed_unsupported())
        {
            Some(IdentityKind::SoftwareMlDsa87)
        } else {
            None
        }
    }

    /// Brief explanation of why stronger hardware, hybrid, or platform-store
    /// choices are not offered.
    pub(crate) fn unavailable_explanation(&self) -> Option<String> {
        let mut parts = Vec::new();
        for result in [
            self.hardware_87.as_ref(),
            self.hardware_65.as_ref(),
            self.hybrid.as_ref(),
            self.software_system.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let CapabilityProbeResult::ConfirmedUnsupported { detail, remedy, .. } = result {
                let text = match remedy {
                    Some(r) => format!("{detail}. {r}"),
                    None => detail.clone(),
                };
                if !parts.contains(&text) {
                    parts.push(text);
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }
}

/// Default focused action for the guarded "Use software alone?" question.
///
/// - Beside hybrid: defaults to `Cancel`.
/// - When software is the only available choice: defaults to `Accept` ("Use software alone").
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SoftwareDefaultAction {
    Cancel,
    Accept,
}

/// Guarded software-only consent prompt shown to interactive clients.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SoftwareConsentPrompt {
    /// Always `"Use software alone?"`.
    pub(crate) question: &'static str,
    pub(crate) tier: SoftwareFallbackTier,
    pub(crate) storage_label: String,
    pub(crate) risk_explanation: String,
    pub(crate) default_action: SoftwareDefaultAction,
}

/// One selectable strategy option presented in the first-use chooser.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChooserOption {
    pub(crate) target: SelectedTarget,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) algorithm_label: &'static str,
    pub(crate) preselected: bool,
    /// Always `None` for hardware and hybrid; populated only for software alone.
    pub(crate) warning: Option<String>,
}

/// Client-facing interactive first-use chooser state ("This machine's identity").
///
/// Never created when hardware ML-DSA (87 or 65) is available: hardware ML-DSA
/// shows preparation only and proceeds automatically.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChooserState {
    pub(crate) heading: &'static str,
    pub(crate) options: Vec<ChooserOption>,
    pub(crate) software_prompt: Option<SoftwareConsentPrompt>,
    pub(crate) unavailable_summary: Option<String>,
    pub(crate) allow_retry: bool,
}

/// Unattended refusal when software-only storage is required without consent.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnattendedRefusal {
    /// Distinct CLI exit status ([`IDENTITY_CONSENT_REQUIRED_EXIT_CODE`]).
    pub(crate) exit_code: u8,
    pub(crate) tier: SoftwareFallbackTier,
    pub(crate) cause: String,
    pub(crate) remedy: String,
    /// At unattended startup with serving requested, local sessions remain usable.
    pub(crate) leaves_local_sessions_usable: bool,
}

/// Remediation state when a probe or explicit override is blocked (lock,
/// permissions, unknown support, timeout, or unavailable explicit strategy).
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectionRemediation {
    pub(crate) target: ProbeTarget,
    pub(crate) cause: CustodyBlockCause,
    pub(crate) detail: String,
    pub(crate) remediation: String,
    pub(crate) retryable: bool,
}

/// Outcome of applying [`IdentityControls`] and [`PqIdentityPolicy`] to
/// [`ProbedCapabilities`].
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelectionDecision {
    /// Ready to prepare and install `target` without asking a chooser.
    Ready {
        target: SelectedTarget,
        storage_label: String,
        /// Preparation completion notice for interactive hardware ML-DSA, e.g.
        /// `"Identity kept in the Secure Enclave (ML-DSA-87)"`.
        prepared_notice: String,
        /// Stderr notice naming the chosen strategy/storage for unattended runs.
        unattended_stderr_notice: Option<String>,
        /// Warning when an explicit override chose a weaker strategy or software alone.
        warning: Option<String>,
        /// Software tier whose consent is newly granted by explicit CLI controls.
        grants_consent: Option<SoftwareFallbackTier>,
    },
    /// Interactive client must present "This machine's identity" chooser or
    /// guarded software consent question.
    Chooser(ChooserState),
    /// Unattended run refused because software-only consent is missing.
    Refused(UnattendedRefusal),
    /// Blocked by permissions, lock, timeout, unknown support, or unavailable explicit choice.
    Remediation(SelectionRemediation),
}

/// Software-only storage risk text tailored to `tier` and `storage_label`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn software_risk_explanation(tier: SoftwareFallbackTier, storage_label: &str) -> String {
    match tier {
        SoftwareFallbackTier::System => format!(
            "Keys kept in {storage_label} alone may be read into memory and extracted from a \
             compromised machine by another process running as this user."
        ),
        SoftwareFallbackTier::File => format!(
            "Keys kept in {storage_label} alone are stored in plaintext on disk, may be \
             extracted from a compromised machine, and travel with backups and copies."
        ),
    }
}

/// Evaluates first-use or explicit replacement selection from `controls`,
/// `probed`, and `policy` without touching hardware or disk.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn evaluate_selection(
    controls: &IdentityControls,
    probed: &ProbedCapabilities,
    policy: &PqIdentityPolicy,
) -> SelectionDecision {
    // Debug and Cargo-run builds quietly default to software ML-DSA-87 in an owner-only file
    // (or `system` if `SHAMAN_IDENTITY_STORE=system` is explicitly set) without hardware probes
    // or software consent prompts.
    if controls.is_debug_or_cargo_default() {
        return match controls.software_store {
            Some(SoftwareStoreControl::System) => match &probed.software_system {
                Some(CapabilityProbeResult::Available { storage_label }) => {
                    SelectionDecision::Ready {
                        target: SelectedTarget::Software(SoftwareFallbackTier::System),
                        storage_label: storage_label.clone(),
                        prepared_notice: format!("Identity kept in {storage_label} (ML-DSA-87)"),
                        unattended_stderr_notice: None,
                        warning: None,
                        grants_consent: None,
                    }
                }
                other => remediation_from_probe(
                    ProbeTarget::SoftwareSystem,
                    other,
                    "SHAMAN_IDENTITY_STORE=system requires the platform credential store",
                ),
            },
            None | Some(SoftwareStoreControl::File) => {
                let storage_label = probed.platform.software_file.clone();
                SelectionDecision::Ready {
                    target: SelectedTarget::Software(SoftwareFallbackTier::File),
                    storage_label: storage_label.clone(),
                    prepared_notice: format!("Identity kept in {storage_label} (ML-DSA-87)"),
                    unattended_stderr_notice: None,
                    warning: None,
                    grants_consent: None,
                }
            }
        };
    }

    // Explicit `--identity` strategy override: never cascades to a weaker strategy.
    if let Some(strategy) = controls.strategy {
        return evaluate_explicit_strategy(strategy, controls, probed, policy);
    }

    // Release default: probe order hardware 87 -> hardware 65 -> hybrid -> software 87.
    // Only ConfirmedUnsupported permits automatic descent.
    match &probed.hardware_87 {
        Some(CapabilityProbeResult::Available { storage_label }) => {
            return ready_hardware(
                SelectedTarget::HardwareMlDsa87,
                storage_label,
                "ML-DSA-87",
                controls,
            );
        }
        Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => {}
        other => {
            return remediation_from_probe(
                ProbeTarget::HardwareMlDsa87,
                other,
                "hardware ML-DSA-87 could not be checked",
            );
        }
    }

    match &probed.hardware_65 {
        Some(CapabilityProbeResult::Available { storage_label }) => {
            return ready_hardware(
                SelectedTarget::HardwareMlDsa65,
                storage_label,
                "ML-DSA-65",
                controls,
            );
        }
        Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => {}
        other => {
            return remediation_from_probe(
                ProbeTarget::HardwareMlDsa65,
                other,
                "hardware ML-DSA-65 could not be checked",
            );
        }
    }

    match &probed.hybrid {
        Some(CapabilityProbeResult::Available { storage_label }) => {
            return match controls.interaction {
                InteractionMode::Unattended => SelectionDecision::Ready {
                    target: SelectedTarget::Hybrid,
                    storage_label: storage_label.clone(),
                    prepared_notice: format!(
                        "Identity split between {storage_label} (P-256 with ML-DSA-65)"
                    ),
                    unattended_stderr_notice: Some(format!(
                        "Using hybrid identity split between {storage_label} (P-256 with \
                         ML-DSA-65). Pass `--identity software` to choose software alone."
                    )),
                    warning: None,
                    grants_consent: None,
                },
                InteractionMode::Interactive => {
                    let software_prompt = resolve_software_tier_for_chooser(controls, probed).map(
                        |(tier, sw_label)| SoftwareConsentPrompt {
                            question: "Use software alone?",
                            tier,
                            storage_label: sw_label.clone(),
                            risk_explanation: software_risk_explanation(tier, &sw_label),
                            default_action: SoftwareDefaultAction::Cancel,
                        },
                    );
                    let mut options = vec![ChooserOption {
                        target: SelectedTarget::Hybrid,
                        title: format!("Split between {storage_label}"),
                        description: "Two keys that must both sign: one hardware keeps, one \
                                      Shaman keeps."
                            .to_owned(),
                        algorithm_label: "P-256 with ML-DSA-65",
                        preselected: true,
                        warning: None,
                    }];
                    if let Some(prompt) = &software_prompt {
                        options.push(ChooserOption {
                            target: SelectedTarget::Software(prompt.tier),
                            title: format!("In {} alone", prompt.storage_label),
                            description: prompt.risk_explanation.clone(),
                            algorithm_label: "ML-DSA-87",
                            preselected: false,
                            warning: Some(prompt.risk_explanation.clone()),
                        });
                    }
                    SelectionDecision::Chooser(ChooserState {
                        heading: "This machine's identity",
                        options,
                        software_prompt,
                        unavailable_summary: probed.unavailable_explanation(),
                        allow_retry: true,
                    })
                }
            };
        }
        Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => {}
        other => {
            return remediation_from_probe(
                ProbeTarget::Hybrid,
                other,
                "hybrid hardware identity could not be checked",
            );
        }
    }

    // Hardware ML-DSA-87, hardware ML-DSA-65, and hybrid are all ConfirmedUnsupported.
    evaluate_software_only(controls, probed, policy, None)
}

fn ready_hardware(
    target: SelectedTarget,
    storage_label: &str,
    algorithm: &str,
    controls: &IdentityControls,
) -> SelectionDecision {
    let prepared_notice = format!("Identity kept in {storage_label} ({algorithm})");
    let unattended_stderr_notice = match controls.interaction {
        InteractionMode::Unattended => Some(format!(
            "Using hardware identity kept in {storage_label} ({algorithm})."
        )),
        InteractionMode::Interactive => None,
    };
    SelectionDecision::Ready {
        target,
        storage_label: storage_label.to_owned(),
        prepared_notice,
        unattended_stderr_notice,
        warning: None,
        grants_consent: None,
    }
}

fn evaluate_explicit_strategy(
    strategy: StrategyControl,
    controls: &IdentityControls,
    probed: &ProbedCapabilities,
    policy: &PqIdentityPolicy,
) -> SelectionDecision {
    match strategy {
        StrategyControl::Hardware => match &probed.hardware_87 {
            Some(CapabilityProbeResult::Available { storage_label }) => ready_hardware(
                SelectedTarget::HardwareMlDsa87,
                storage_label,
                "ML-DSA-87",
                controls,
            ),
            Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => match &probed.hardware_65 {
                Some(CapabilityProbeResult::Available { storage_label }) => ready_hardware(
                    SelectedTarget::HardwareMlDsa65,
                    storage_label,
                    "ML-DSA-65",
                    controls,
                ),
                other => remediation_from_probe(
                    ProbeTarget::HardwareMlDsa65,
                    other,
                    "`--identity hardware` requires hardware ML-DSA-87 or ML-DSA-65",
                ),
            },
            other => remediation_from_probe(
                ProbeTarget::HardwareMlDsa87,
                other,
                "`--identity hardware` requires hardware ML-DSA-87 or ML-DSA-65",
            ),
        },
        StrategyControl::Hybrid => match &probed.hybrid {
            Some(CapabilityProbeResult::Available { storage_label }) => {
                let stronger_hardware_available = probed
                    .hardware_87
                    .as_ref()
                    .is_some_and(CapabilityProbeResult::is_available)
                    || probed
                        .hardware_65
                        .as_ref()
                        .is_some_and(CapabilityProbeResult::is_available);
                let stronger_hardware_confirmed_unsupported = probed
                    .hardware_87
                    .as_ref()
                    .is_some_and(CapabilityProbeResult::is_confirmed_unsupported)
                    && probed
                        .hardware_65
                        .as_ref()
                        .is_some_and(CapabilityProbeResult::is_confirmed_unsupported);
                let warning = if stronger_hardware_available {
                    Some(
                        "`--identity hybrid` explicitly selected a weaker hybrid identity even \
                         though hardware ML-DSA is available on this machine."
                            .to_owned(),
                    )
                } else if !stronger_hardware_confirmed_unsupported && controls.build.is_release() {
                    Some(
                        "`--identity hybrid` explicitly selected hybrid storage; omit \
                         `--identity` to prefer hardware ML-DSA where supported."
                            .to_owned(),
                    )
                } else {
                    None
                };
                let unattended_stderr_notice = match controls.interaction {
                    InteractionMode::Unattended => Some(format!(
                        "Using hybrid identity split between {storage_label} (P-256 with \
                         ML-DSA-65), as requested by `--identity hybrid`."
                    )),
                    InteractionMode::Interactive => None,
                };
                SelectionDecision::Ready {
                    target: SelectedTarget::Hybrid,
                    storage_label: storage_label.clone(),
                    prepared_notice: format!(
                        "Identity split between {storage_label} (P-256 with ML-DSA-65)"
                    ),
                    unattended_stderr_notice,
                    warning,
                    grants_consent: None,
                }
            }
            other => remediation_from_probe(
                ProbeTarget::Hybrid,
                other,
                "`--identity hybrid` requires both a hardware P-256 key and a software ML-DSA-65 \
                 store (never a plaintext file)",
            ),
        },
        StrategyControl::Software => {
            let stronger_available = probed
                .hardware_87
                .as_ref()
                .is_some_and(CapabilityProbeResult::is_available)
                || probed
                    .hardware_65
                    .as_ref()
                    .is_some_and(CapabilityProbeResult::is_available)
                || probed
                    .hybrid
                    .as_ref()
                    .is_some_and(CapabilityProbeResult::is_available);
            let stronger_confirmed_unsupported = probed
                .hardware_87
                .as_ref()
                .is_some_and(CapabilityProbeResult::is_confirmed_unsupported)
                && probed
                    .hardware_65
                    .as_ref()
                    .is_some_and(CapabilityProbeResult::is_confirmed_unsupported)
                && probed
                    .hybrid
                    .as_ref()
                    .is_some_and(CapabilityProbeResult::is_confirmed_unsupported);
            let stronger_note = if stronger_available {
                Some(
                    "`--identity software` explicitly chose software alone even though stronger \
                     hardware-backed protection is available on this machine."
                        .to_owned(),
                )
            } else if !stronger_confirmed_unsupported && controls.build.is_release() {
                Some(
                    "`--identity software` explicitly chose software alone without using \
                     hardware-backed protection."
                        .to_owned(),
                )
            } else {
                None
            };
            evaluate_software_only(controls, probed, policy, stronger_note)
        }
    }
}

fn evaluate_software_only(
    controls: &IdentityControls,
    probed: &ProbedCapabilities,
    policy: &PqIdentityPolicy,
    override_note: Option<String>,
) -> SelectionDecision {
    let (tier, storage_label) = match controls.software_store {
        Some(SoftwareStoreControl::File) => (
            SoftwareFallbackTier::File,
            probed.platform.software_file.clone(),
        ),
        Some(SoftwareStoreControl::System) => match &probed.software_system {
            Some(CapabilityProbeResult::Available { storage_label }) => {
                (SoftwareFallbackTier::System, storage_label.clone())
            }
            other => {
                return remediation_from_probe(
                    ProbeTarget::SoftwareSystem,
                    other,
                    "SHAMAN_IDENTITY_STORE=system requires the platform credential store and will \
                     not fall back to a plaintext file",
                );
            }
        },
        None => match &probed.software_system {
            Some(CapabilityProbeResult::Available { storage_label }) => {
                (SoftwareFallbackTier::System, storage_label.clone())
            }
            Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => (
                SoftwareFallbackTier::File,
                probed.platform.software_file.clone(),
            ),
            other => {
                return remediation_from_probe(
                    ProbeTarget::SoftwareSystem,
                    other,
                    "the platform credential store could not be reached; refusing to fall back \
                     silently to a plaintext file",
                );
            }
        },
    };

    let cli_consented = controls.cli_grants_consent(tier);
    let policy_consented = policy.allows_software(tier);

    if cli_consented || policy_consented {
        let risk = software_risk_explanation(tier, &storage_label);
        let warning = if controls.warns_of_software() {
            Some(match override_note {
                Some(note) => format!("{note} {risk}"),
                None => risk,
            })
        } else {
            override_note
        };
        let unattended_stderr_notice = match controls.interaction {
            InteractionMode::Unattended => Some(format!(
                "Using software-only identity kept in {storage_label} (ML-DSA-87)."
            )),
            InteractionMode::Interactive => None,
        };
        return SelectionDecision::Ready {
            target: SelectedTarget::Software(tier),
            storage_label: storage_label.clone(),
            prepared_notice: format!("Identity kept in {storage_label} (ML-DSA-87)"),
            unattended_stderr_notice,
            warning,
            grants_consent: (cli_consented && !policy_consented).then_some(tier),
        };
    }

    // Missing consent for `tier`.
    match controls.interaction {
        InteractionMode::Unattended => {
            let remedy = match tier {
                SoftwareFallbackTier::System => format!(
                    "Run with `--identity software` to consent to keeping this machine's identity \
                     in {storage_label} alone."
                ),
                SoftwareFallbackTier::File => format!(
                    "Run with `--identity software` and `SHAMAN_IDENTITY_STORE=file` to consent \
                     to keeping this machine's identity in {storage_label} alone."
                ),
            };
            let cause = match probed.unavailable_explanation() {
                Some(why) => format!(
                    "{why} Software-only identity storage in {storage_label} requires explicit \
                     consent on this machine."
                ),
                None => format!(
                    "Software-only identity storage in {storage_label} requires explicit consent \
                     on this machine."
                ),
            };
            SelectionDecision::Refused(UnattendedRefusal {
                exit_code: IDENTITY_CONSENT_REQUIRED_EXIT_CODE,
                tier,
                cause,
                remedy,
                leaves_local_sessions_usable: true,
            })
        }
        InteractionMode::Interactive => {
            let risk = software_risk_explanation(tier, &storage_label);
            let prompt = SoftwareConsentPrompt {
                question: "Use software alone?",
                tier,
                storage_label: storage_label.clone(),
                risk_explanation: risk.clone(),
                default_action: SoftwareDefaultAction::Accept,
            };
            SelectionDecision::Chooser(ChooserState {
                heading: "This machine's identity",
                options: vec![ChooserOption {
                    target: SelectedTarget::Software(tier),
                    title: format!("In {storage_label} alone"),
                    description: risk.clone(),
                    algorithm_label: "ML-DSA-87",
                    preselected: true,
                    warning: Some(risk),
                }],
                software_prompt: Some(prompt),
                unavailable_summary: probed.unavailable_explanation(),
                allow_retry: true,
            })
        }
    }
}

fn resolve_software_tier_for_chooser(
    controls: &IdentityControls,
    probed: &ProbedCapabilities,
) -> Option<(SoftwareFallbackTier, String)> {
    match controls.software_store {
        Some(SoftwareStoreControl::File) => Some((
            SoftwareFallbackTier::File,
            probed.platform.software_file.clone(),
        )),
        Some(SoftwareStoreControl::System) => match &probed.software_system {
            Some(CapabilityProbeResult::Available { storage_label }) => {
                Some((SoftwareFallbackTier::System, storage_label.clone()))
            }
            _ => None,
        },
        None => match &probed.software_system {
            Some(CapabilityProbeResult::Available { storage_label }) => {
                Some((SoftwareFallbackTier::System, storage_label.clone()))
            }
            Some(CapabilityProbeResult::ConfirmedUnsupported { .. }) => Some((
                SoftwareFallbackTier::File,
                probed.platform.software_file.clone(),
            )),
            _ => None,
        },
    }
}

fn remediation_from_probe(
    target: ProbeTarget,
    result: &Option<CapabilityProbeResult>,
    fallback_detail: &str,
) -> SelectionDecision {
    match result.as_ref() {
        Some(CapabilityProbeResult::Blocked {
            cause,
            detail,
            remediation,
        }) => SelectionDecision::Remediation(SelectionRemediation {
            target,
            cause: *cause,
            detail: detail.clone(),
            remediation: remediation.clone(),
            retryable: true,
        }),
        Some(CapabilityProbeResult::TimedOut { detail }) => {
            SelectionDecision::Remediation(SelectionRemediation {
                target,
                cause: CustodyBlockCause::TimedOut,
                detail: detail.clone(),
                remediation: "Nothing has been created or changed. Check hardware or credential \
                              store availability and try again."
                    .to_owned(),
                retryable: true,
            })
        }
        Some(CapabilityProbeResult::ConfirmedUnsupported { detail, remedy, .. }) => {
            SelectionDecision::Remediation(SelectionRemediation {
                target,
                cause: CustodyBlockCause::ExplicitChoiceUnsupported,
                detail: format!("{fallback_detail}: {detail}"),
                remediation: remedy.clone().unwrap_or_else(|| {
                    "Choose a supported strategy on this machine or omit the explicit override."
                        .to_owned()
                }),
                retryable: false,
            })
        }
        Some(CapabilityProbeResult::Available { .. }) | None => {
            SelectionDecision::Remediation(SelectionRemediation {
                target,
                cause: CustodyBlockCause::UnknownSupport,
                detail: fallback_detail.to_owned(),
                remediation: "Try probing again to determine what this machine supports."
                    .to_owned(),
                retryable: true,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Release builds keep a new key in hardware first, and debug builds and
    /// builds Cargo runs, whatever their profile, quietly in the file;
    /// `SHAMAN_IDENTITY_STORE` overrides any of them, naming the one store a
    /// new key is kept in.
    #[test]
    fn the_build_selects_the_store_and_shaman_identity_store_overrides_it() {
        use IdentityStoreChoice::{File, Hardware, System};

        assert_eq!(
            Selection::for_build(false, false, None).creation(),
            Creation::HardwareFirst
        );
        assert_eq!(
            Selection::for_build(true, false, None).creation(),
            Creation::Only(File)
        );
        assert_eq!(
            Selection::for_build(false, true, None).creation(),
            Creation::Only(File)
        );
        assert_eq!(
            Selection::for_build(true, true, None).creation(),
            Creation::Only(File)
        );
        assert_eq!(
            Selection::for_build(false, true, None).why(),
            "builds Cargo runs keep it there unless SHAMAN_IDENTITY_STORE=system"
        );
        for debug_build in [false, true] {
            for run_by_cargo in [false, true] {
                for chosen in [Hardware, System, File] {
                    let selection = Selection::for_build(debug_build, run_by_cargo, Some(chosen));
                    assert_eq!(selection.creation(), Creation::Only(chosen));
                    assert_eq!(selection.chose_software(), chosen != Hardware);
                    assert_eq!(selection.moves_file_into_store(), chosen == System);
                    assert_eq!(
                        selection.warns_of_software(),
                        !debug_build && !run_by_cargo,
                        "only a build as it ships warns of a key in software"
                    );
                }
            }
        }
        assert_eq!(
            Selection::ReleaseBuild.software_warning().as_deref(),
            Some(
                "Server identity key is kept in software, not hardware-backed: where this \
                 machine's hardware can keep it, Move to hardware in /serve, or `shaman server \
                 identity rotate --yes`, moves it there"
            )
        );
        for store in [System, File] {
            assert_eq!(
                Selection::Chosen {
                    store,
                    shipped: true
                }
                .software_warning(),
                Some(format!(
                    "Server identity key is kept in software, not hardware-backed, as \
                     SHAMAN_IDENTITY_STORE={store} chooses: unset SHAMAN_IDENTITY_STORE, and \
                     then, where this machine's hardware can keep it, Move to hardware in \
                     /serve, or `shaman server identity rotate --yes`, moves it there"
                )),
                "a replacement {store} keeps is no move to hardware"
            );
        }
        assert_eq!(Selection::DebugBuild.software_warning(), None);
        assert!(Selection::ReleaseBuild.warns_of_software());
        assert!(!Selection::DebugBuild.warns_of_software());
        assert!(!Selection::CargoRun.warns_of_software());
        assert!(Selection::ReleaseBuild.moves_file_into_store());
        assert!(!Selection::DebugBuild.moves_file_into_store());
        assert!(!Selection::CargoRun.moves_file_into_store());

        assert_eq!("hardware".parse::<IdentityStoreChoice>().unwrap(), Hardware);
        assert_eq!("system".parse::<IdentityStoreChoice>().unwrap(), System);
        assert_eq!("file".parse::<IdentityStoreChoice>().unwrap(), File);
        for chosen in [Hardware, System, File] {
            assert_eq!(
                chosen.to_string().parse::<IdentityStoreChoice>().unwrap(),
                chosen
            );
        }
        let error = "keychain".parse::<IdentityStoreChoice>().unwrap_err();
        assert_eq!(
            error.to_string(),
            "the identity store is `hardware`, `system` or `file`, not \"keychain\""
        );
    }

    /// This build, run by Cargo as every test is, keeps a new key in the
    /// file whatever its profile — a debug build, or a release one Cargo
    /// runs — so no test's Server keeps one in the store of the machine it
    /// runs on unless `SHAMAN_IDENTITY_STORE` chooses it.
    #[test]
    fn a_build_cargo_runs_selects_the_file_whatever_its_profile() {
        let selected = Selection::for_this_build(None);
        let expected = if cfg!(debug_assertions) {
            Selection::DebugBuild
        } else {
            Selection::CargoRun
        };
        assert_eq!(selected, expected);
        assert_eq!(
            selected.creation(),
            Creation::Only(IdentityStoreChoice::File)
        );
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

    fn release_controls(
        strategy: Option<StrategyControl>,
        software_store: Option<SoftwareStoreControl>,
        interaction: InteractionMode,
    ) -> IdentityControls {
        IdentityControls {
            build: IdentityBuildKind::Release,
            strategy,
            software_store,
            interaction,
        }
    }

    #[test]
    fn pq_controls_parse_strategy_and_reject_hardware_in_store_env() {
        assert_eq!(
            "hardware".parse::<StrategyControl>().unwrap(),
            StrategyControl::Hardware
        );
        assert_eq!(
            "hybrid".parse::<StrategyControl>().unwrap(),
            StrategyControl::Hybrid
        );
        assert_eq!(
            "software".parse::<StrategyControl>().unwrap(),
            StrategyControl::Software
        );
        assert!("p256".parse::<StrategyControl>().is_err());

        assert_eq!(
            "system".parse::<SoftwareStoreControl>().unwrap(),
            SoftwareStoreControl::System
        );
        assert_eq!(
            "file".parse::<SoftwareStoreControl>().unwrap(),
            SoftwareStoreControl::File
        );
        let hw_err = "hardware".parse::<SoftwareStoreControl>().unwrap_err();
        assert!(
            hw_err.to_string().contains("--identity hardware"),
            "{hw_err}"
        );
    }

    #[test]
    fn release_selection_prefers_hardware_87_then_65_without_chooser() {
        let policy = PqIdentityPolicy::default();
        let probed_87 = ProbedCapabilities {
            hardware_87: Some(available("the Secure Enclave")),
            ..ProbedCapabilities::default()
        };
        let decision = evaluate_selection(
            &release_controls(None, None, InteractionMode::Interactive),
            &probed_87,
            &policy,
        );
        match decision {
            SelectionDecision::Ready {
                target,
                prepared_notice,
                warning,
                ..
            } => {
                assert_eq!(target, SelectedTarget::HardwareMlDsa87);
                assert_eq!(
                    prepared_notice,
                    "Identity kept in the Secure Enclave (ML-DSA-87)"
                );
                assert_eq!(warning, None);
            }
            other => panic!("expected Ready for hardware 87, got {other:?}"),
        }

        // Confirmed lack of 87 descends to 65 automatically.
        let probed_65 = ProbedCapabilities {
            hardware_87: Some(unsupported(
                UnsupportedReason::AlgorithmUnsupported,
                "ML-DSA-87 not supported",
            )),
            hardware_65: Some(available("the Secure Enclave")),
            ..ProbedCapabilities::default()
        };
        let decision = evaluate_selection(
            &release_controls(None, None, InteractionMode::Unattended),
            &probed_65,
            &policy,
        );
        match decision {
            SelectionDecision::Ready {
                target,
                prepared_notice,
                unattended_stderr_notice,
                ..
            } => {
                assert_eq!(target, SelectedTarget::HardwareMlDsa65);
                assert_eq!(
                    prepared_notice,
                    "Identity kept in the Secure Enclave (ML-DSA-65)"
                );
                assert!(unattended_stderr_notice.is_some());
            }
            other => panic!("expected Ready for hardware 65, got {other:?}"),
        }
    }

    #[test]
    fn release_selection_never_descends_on_blocked_or_unknown_or_timeout() {
        let policy = PqIdentityPolicy::default();
        for (cause, result) in [
            (
                CustodyBlockCause::PermissionDenied,
                CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::PermissionDenied,
                    detail: "permission denied on /dev/tpmrm0".to_owned(),
                    remediation: "Add user to tss group".to_owned(),
                },
            ),
            (
                CustodyBlockCause::UnknownSupport,
                CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail: "ambiguous hardware probe failure".to_owned(),
                    remediation: "Retry probe".to_owned(),
                },
            ),
            (
                CustodyBlockCause::TimedOut,
                CapabilityProbeResult::TimedOut {
                    detail: "probe exceeded 10s budget".to_owned(),
                },
            ),
        ] {
            let probed = ProbedCapabilities {
                hardware_87: Some(unsupported(
                    UnsupportedReason::DeferredPlatformSupport,
                    "deferred",
                )),
                hardware_65: Some(unsupported(
                    UnsupportedReason::DeferredPlatformSupport,
                    "deferred",
                )),
                hybrid: Some(result),
                software_system: Some(available("the Secret Service keyring")),
                ..ProbedCapabilities::default()
            };
            let decision = evaluate_selection(
                &release_controls(None, None, InteractionMode::Unattended),
                &probed,
                &policy,
            );
            match decision {
                SelectionDecision::Remediation(rem) => {
                    assert_eq!(rem.cause, cause);
                    assert!(rem.retryable);
                }
                other => panic!("expected Remediation for {cause:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn hybrid_auto_selects_unattended_and_preselects_with_cancel_software_default_interactive() {
        let policy = PqIdentityPolicy::default();
        let probed = ProbedCapabilities {
            hardware_87: Some(unsupported(
                UnsupportedReason::DeferredPlatformSupport,
                "native TPM ML-DSA deferred",
            )),
            hardware_65: Some(unsupported(
                UnsupportedReason::DeferredPlatformSupport,
                "native TPM ML-DSA deferred",
            )),
            hybrid: Some(available("the TPM and Windows credential store")),
            software_system: Some(available("Windows credential store")),
            ..ProbedCapabilities::default()
        };

        // Unattended chooses hybrid automatically without software consent.
        match evaluate_selection(
            &release_controls(None, None, InteractionMode::Unattended),
            &probed,
            &policy,
        ) {
            SelectionDecision::Ready {
                target,
                unattended_stderr_notice,
                warning,
                ..
            } => {
                assert_eq!(target, SelectedTarget::Hybrid);
                assert!(unattended_stderr_notice.is_some());
                assert_eq!(warning, None);
            }
            other => panic!("expected Ready(Hybrid), got {other:?}"),
        }

        // Interactive shows chooser with hybrid preselected (no warning) and guarded software
        // defaulting to Cancel.
        match evaluate_selection(
            &release_controls(None, None, InteractionMode::Interactive),
            &probed,
            &policy,
        ) {
            SelectionDecision::Chooser(chooser) => {
                assert_eq!(chooser.heading, "This machine's identity");
                assert_eq!(chooser.options[0].target, SelectedTarget::Hybrid);
                assert!(chooser.options[0].preselected);
                assert_eq!(chooser.options[0].warning, None);
                let prompt = chooser
                    .software_prompt
                    .expect("software prompt beside hybrid");
                assert_eq!(prompt.question, "Use software alone?");
                assert_eq!(prompt.default_action, SoftwareDefaultAction::Cancel);
                assert_eq!(prompt.tier, SoftwareFallbackTier::System);
            }
            other => panic!("expected Chooser, got {other:?}"),
        }
    }

    #[test]
    fn software_only_requires_consent_unattended_and_defaults_accept_interactive() {
        let probed = ProbedCapabilities {
            hardware_87: Some(unsupported(UnsupportedReason::NoHardware, "no hardware")),
            hardware_65: Some(unsupported(UnsupportedReason::NoHardware, "no hardware")),
            hybrid: Some(unsupported(UnsupportedReason::NoHardware, "no TPM")),
            software_system: Some(available("the Secret Service keyring")),
            ..ProbedCapabilities::default()
        };
        let empty_policy = PqIdentityPolicy::default();

        // Unattended refuses missing software consent with distinct exit status.
        match evaluate_selection(
            &release_controls(None, None, InteractionMode::Unattended),
            &probed,
            &empty_policy,
        ) {
            SelectionDecision::Refused(refusal) => {
                assert_eq!(refusal.exit_code, IDENTITY_CONSENT_REQUIRED_EXIT_CODE);
                assert_eq!(refusal.tier, SoftwareFallbackTier::System);
                assert!(refusal.remedy.contains("--identity software"));
                assert!(refusal.leaves_local_sessions_usable);
            }
            other => panic!("expected Refused, got {other:?}"),
        }

        // Interactive defaults to Accept ("Use software alone") when software is the only choice.
        match evaluate_selection(
            &release_controls(None, None, InteractionMode::Interactive),
            &probed,
            &empty_policy,
        ) {
            SelectionDecision::Chooser(chooser) => {
                let prompt = chooser.software_prompt.expect("software-only prompt");
                assert_eq!(prompt.question, "Use software alone?");
                assert_eq!(prompt.default_action, SoftwareDefaultAction::Accept);
            }
            other => panic!("expected Chooser, got {other:?}"),
        }

        // SHAMAN_IDENTITY_STORE=file alone grants NO consent.
        match evaluate_selection(
            &release_controls(
                None,
                Some(SoftwareStoreControl::File),
                InteractionMode::Unattended,
            ),
            &probed,
            &empty_policy,
        ) {
            SelectionDecision::Refused(refusal) => {
                assert_eq!(refusal.exit_code, IDENTITY_CONSENT_REQUIRED_EXIT_CODE);
                assert_eq!(refusal.tier, SoftwareFallbackTier::File);
                assert!(refusal.remedy.contains("SHAMAN_IDENTITY_STORE=file"));
            }
            other => panic!("expected Refused for file without consent, got {other:?}"),
        }

        // Both --identity software AND SHAMAN_IDENTITY_STORE=file grants file consent.
        match evaluate_selection(
            &release_controls(
                Some(StrategyControl::Software),
                Some(SoftwareStoreControl::File),
                InteractionMode::Unattended,
            ),
            &probed,
            &empty_policy,
        ) {
            SelectionDecision::Ready {
                target,
                grants_consent,
                warning,
                ..
            } => {
                assert_eq!(target, SelectedTarget::Software(SoftwareFallbackTier::File));
                assert_eq!(grants_consent, Some(SoftwareFallbackTier::File));
                assert!(
                    warning
                        .as_deref()
                        .is_some_and(|w| w.contains("backups and copies"))
                );
            }
            other => panic!("expected Ready(Software(File)), got {other:?}"),
        }

        // System consent alone never cascades to file when system store is unavailable.
        let mut system_only_policy = PqIdentityPolicy::default();
        system_only_policy.grant_consent(SoftwareFallbackTier::System);
        let headless = ProbedCapabilities {
            software_system: Some(unsupported(
                UnsupportedReason::NoPlatformStore,
                "no Secret Service",
            )),
            ..probed.clone()
        };
        match evaluate_selection(
            &release_controls(None, None, InteractionMode::Unattended),
            &headless,
            &system_only_policy,
        ) {
            SelectionDecision::Refused(refusal) => {
                assert_eq!(refusal.tier, SoftwareFallbackTier::File);
                assert_eq!(refusal.exit_code, IDENTITY_CONSENT_REQUIRED_EXIT_CODE);
            }
            other => panic!("expected Refused(File) with only system consent, got {other:?}"),
        }
    }

    #[test]
    fn explicit_weaker_overrides_warn_and_debug_defaults_quietly_to_file() {
        let policy = PqIdentityPolicy::default();
        let rich_machine = ProbedCapabilities {
            hardware_87: Some(available("the Secure Enclave")),
            hybrid: Some(available("the Secure Enclave and login keychain")),
            software_system: Some(available("the login keychain")),
            ..ProbedCapabilities::default()
        };

        // Explicit --identity hybrid even when hardware 87 is available warns.
        match evaluate_selection(
            &release_controls(
                Some(StrategyControl::Hybrid),
                None,
                InteractionMode::Unattended,
            ),
            &rich_machine,
            &policy,
        ) {
            SelectionDecision::Ready {
                target, warning, ..
            } => {
                assert_eq!(target, SelectedTarget::Hybrid);
                assert!(warning.is_some());
            }
            other => panic!("expected Ready(Hybrid) with warning, got {other:?}"),
        }

        // Debug & Cargo-run default quietly selects software file without touching hardware.
        for build in [IdentityBuildKind::Debug, IdentityBuildKind::CargoRun] {
            let controls = IdentityControls {
                build,
                strategy: None,
                software_store: None,
                interaction: InteractionMode::Unattended,
            };
            match evaluate_selection(&controls, &ProbedCapabilities::default(), &policy) {
                SelectionDecision::Ready {
                    target,
                    warning,
                    grants_consent,
                    ..
                } => {
                    assert_eq!(target, SelectedTarget::Software(SoftwareFallbackTier::File));
                    assert_eq!(warning, None);
                    assert_eq!(grants_consent, None);
                }
                other => panic!("expected quiet debug default, got {other:?}"),
            }
        }
    }

    #[test]
    fn explicit_strategy_and_store_overrides_never_cascade_and_include_software_system_unavailable()
    {
        let mut policy = PqIdentityPolicy::default();
        policy.grant_consent(SoftwareFallbackTier::System);
        policy.grant_consent(SoftwareFallbackTier::File);

        // 1. `--identity hardware`: descends 87 -> 65 on ConfirmedUnsupported, fails without
        // cascading to hybrid/software when both 87 and 65 are unsupported.
        let hw65_only = ProbedCapabilities {
            hardware_87: Some(unsupported(
                UnsupportedReason::AlgorithmUnsupported,
                "no ML-DSA-87",
            )),
            hardware_65: Some(available("the Secure Enclave")),
            hybrid: Some(available("the Secure Enclave and login keychain")),
            ..ProbedCapabilities::default()
        };
        match evaluate_selection(
            &release_controls(
                Some(StrategyControl::Hardware),
                None,
                InteractionMode::Unattended,
            ),
            &hw65_only,
            &policy,
        ) {
            SelectionDecision::Ready { target, .. } => {
                assert_eq!(target, SelectedTarget::HardwareMlDsa65);
            }
            other => panic!("expected Ready(HardwareMlDsa65), got {other:?}"),
        }

        let hybrid_only = ProbedCapabilities {
            hardware_87: Some(unsupported(
                UnsupportedReason::DeferredPlatformSupport,
                "no TPM ML-DSA-87",
            )),
            hardware_65: Some(unsupported(
                UnsupportedReason::DeferredPlatformSupport,
                "no TPM ML-DSA-65",
            )),
            hybrid: Some(available("the TPM and Windows credential store")),
            software_system: Some(available("Windows credential store")),
            ..ProbedCapabilities::default()
        };
        match evaluate_selection(
            &release_controls(
                Some(StrategyControl::Hardware),
                None,
                InteractionMode::Unattended,
            ),
            &hybrid_only,
            &policy,
        ) {
            SelectionDecision::Remediation(rem) => {
                assert_eq!(rem.cause, CustodyBlockCause::ExplicitChoiceUnsupported);
                assert!(!rem.retryable);
            }
            other => panic!("expected Remediation (no cascade to hybrid), got {other:?}"),
        }

        // 2. `--identity hybrid`: fails without cascading to software when hybrid is unavailable.
        let software_only = ProbedCapabilities {
            hardware_87: Some(unsupported(UnsupportedReason::NoHardware, "no hardware")),
            hardware_65: Some(unsupported(UnsupportedReason::NoHardware, "no hardware")),
            hybrid: Some(unsupported(UnsupportedReason::NoHardware, "no TPM")),
            software_system: Some(unsupported(
                UnsupportedReason::NoPlatformStore,
                "no Secret Service daemon running",
            )),
            ..ProbedCapabilities::default()
        };
        match evaluate_selection(
            &release_controls(
                Some(StrategyControl::Hybrid),
                None,
                InteractionMode::Unattended,
            ),
            &software_only,
            &policy,
        ) {
            SelectionDecision::Remediation(rem) => {
                assert_eq!(rem.cause, CustodyBlockCause::ExplicitChoiceUnsupported);
            }
            other => panic!("expected Remediation (no cascade to software), got {other:?}"),
        }

        // 3. `SHAMAN_IDENTITY_STORE=system`: never cascades to file (release default,
        // `--identity software`, or debug build).
        for controls in [
            release_controls(
                None,
                Some(SoftwareStoreControl::System),
                InteractionMode::Unattended,
            ),
            release_controls(
                Some(StrategyControl::Software),
                Some(SoftwareStoreControl::System),
                InteractionMode::Unattended,
            ),
            IdentityControls {
                build: IdentityBuildKind::Debug,
                strategy: None,
                software_store: Some(SoftwareStoreControl::System),
                interaction: InteractionMode::Unattended,
            },
        ] {
            match evaluate_selection(&controls, &software_only, &policy) {
                SelectionDecision::Remediation(rem) => {
                    assert_eq!(rem.target, ProbeTarget::SoftwareSystem);
                }
                other => {
                    panic!(
                        "expected Remediation (SHAMAN_IDENTITY_STORE=system must never cascade to \
                         file) for {controls:?}, got {other:?}"
                    )
                }
            }
        }

        // 4. `unavailable_explanation` includes `software_system` when ConfirmedUnsupported.
        let explanation = software_only
            .unavailable_explanation()
            .expect("unavailable explanation");
        assert!(
            explanation.contains("no Secret Service daemon running"),
            "{explanation}"
        );
    }
}
