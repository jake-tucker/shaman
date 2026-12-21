//! A Server's identity key as its own API tells of it (ADR-0096): why a use
//! of the key could not get it, which any Peer may be told beside a refusal
//! (ADR-0078), and, as server administration refused to Peers and offered to
//! no Sidekick, how the key stands, where a new one may be kept, and
//! replacing it or starting again without it.

use serde::{Deserialize, Serialize};

/// The event the Server's own event stream pushes how its identity key
/// stands under: as a Client connects, and again whenever that changes.
pub const IDENTITY_STANDING_EVENT: &str = "identity_standing";

/// Why a use of this Server's identity key could not get it, carried beside
/// the refusal of whatever needed it, and what can be done about it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IdentityKeyProblem {
    pub disposition: IdentityProblemDisposition,
    /// The hardware it concerns, as its user knows it — "Secure Enclave",
    /// "TPM 2.0" — where it concerns hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_backend: Option<String>,
    /// What failed, worded for its user.
    pub cause: String,
    /// What its user can do about it, where there is anything.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remediation: String,
    /// What starting again with a new identity would end, where only that
    /// puts it right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_radius: Option<IdentityBlastRadius>,
}

/// What can be done about an identity key a use could not get.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IdentityProblemDisposition {
    /// No hardware can keep a new key, and this machine's user may allow
    /// software to, of which `strongest_software_tier` is the strongest that
    /// would.
    FallbackEligible {
        strongest_software_tier: SoftwareFallbackTier,
    },
    /// The login keychain a Secure Enclave key's blob is kept in is to be
    /// unlocked.
    FixableUnlock,
    /// The key is gone for good, or refused for good: only a new identity
    /// puts it right.
    ConfirmedPermanentLoss,
    /// Something its user can put right stands in the way, and the key may
    /// yet be got: nothing is to be given up for it.
    RemediationOnly,
    /// A kind this build does not know, from a side newer than it: what was
    /// said of it is all there is to show.
    #[serde(other)]
    Unknown,
}

/// Software a Server's user may let a new identity key be kept in where no
/// hardware can keep it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum SoftwareFallbackTier {
    /// The platform credential store.
    System,
    /// An owner-only file in the data directory.
    File,
    /// A tier this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl std::fmt::Display for SoftwareFallbackTier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::System => "system",
            Self::File => "file",
            Self::Unknown => "unknown",
        })
    }
}

/// What a new identity would end: this Server's Pairings with its Peers and
/// with its Remotes, and its Logins at its Relays.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IdentityBlastRadius {
    #[serde(default)]
    pub peers: u64,
    #[serde(default)]
    pub remotes: u64,
    #[serde(default)]
    pub relay_logins: u64,
}

/// Where a Server's identity key is kept, if anywhere yet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IdentityBacking {
    /// Nowhere: none has been made yet, or it was let go of.
    None,
    /// In hardware, as `backend` names it.
    Hardware {
        backend: String,
        fingerprint: String,
    },
    /// In software of the tier `tier`. Where hardware was found able to keep
    /// a key instead, `hardware_available`; and whether this machine's user
    /// dismissed the notice saying so for this very key.
    Software {
        tier: SoftwareFallbackTier,
        fingerprint: String,
        #[serde(default)]
        hardware_available: bool,
        #[serde(default)]
        notice_dismissed: bool,
    },
}

impl IdentityBacking {
    /// The key's fingerprint, where there is a key.
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Hardware { fingerprint, .. } | Self::Software { fingerprint, .. } => {
                Some(fingerprint)
            }
        }
    }
}

/// Canonical strategy tag stored beside a paired Peer's or Remote's fingerprint
/// or reported for a local identity (ADR-0115, Spec #1130).
///
/// Unknown values from a newer Shaman deserialize as [`Self::Unknown`] so saved
/// state is preserved while authentication fails closed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IdentityStrategyTag {
    Hardware,
    Hybrid,
    Software,
    #[serde(other)]
    Unknown,
}

/// Canonical signature algorithm tag stored beside a paired Peer's or Remote's
/// fingerprint or reported for a local identity (ADR-0115, Spec #1130).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
pub enum IdentityAlgorithmTag {
    #[serde(rename = "ml_dsa_87")]
    MlDsa87,
    #[serde(rename = "ml_dsa_65")]
    MlDsa65,
    #[serde(rename = "id_mldsa65_ecdsa_p256_sha512")]
    MlDsa65EcdsaP256Sha512,
    #[serde(other)]
    Unknown,
}

impl IdentityAlgorithmTag {
    /// Human-readable algorithm name for local and remote identity details.
    pub const fn display_name(self) -> Option<&'static str> {
        match self {
            Self::MlDsa87 => Some("ML-DSA-87"),
            Self::MlDsa65 => Some("ML-DSA-65"),
            Self::MlDsa65EcdsaP256Sha512 => Some("P-256 with ML-DSA-65"),
            Self::Unknown => None,
        }
    }
}

/// Canonical post-quantum identity row used to key voluntary upgrade offers and
/// per-`(fingerprint, best_available)` persistent dismissals (ADR-0116, #1116).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum IdentityKindId {
    #[serde(rename = "hardware_ml_dsa_87")]
    HardwareMlDsa87,
    #[serde(rename = "hardware_ml_dsa_65")]
    HardwareMlDsa65,
    #[serde(rename = "hybrid_ml_dsa_65_ecdsa_p256_sha512")]
    HybridMlDsa65EcdsaP256Sha512,
    #[serde(rename = "software_ml_dsa_87")]
    SoftwareMlDsa87,
    #[serde(other)]
    Unknown,
}

impl IdentityKindId {
    /// Strength rank in first-use order: hardware ML-DSA-87 > hardware ML-DSA-65 >
    /// hybrid > software ML-DSA-87.
    pub const fn strength_rank(self) -> u8 {
        match self {
            Self::HardwareMlDsa87 => 4,
            Self::HardwareMlDsa65 => 3,
            Self::HybridMlDsa65EcdsaP256Sha512 => 2,
            Self::SoftwareMlDsa87 => 1,
            Self::Unknown => 0,
        }
    }
}

/// Authenticated identity metadata saved beside a paired Peer's or Remote's
/// full fingerprint for offline details (ADR-0115, #1123).
///
/// Taken ONLY from successful authentication at pairing and kept for the life
/// of the pairing. A failed authentication attempt never updates these fields.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SavedIdentityDetails {
    pub strategy: IdentityStrategyTag,
    pub algorithm: IdentityAlgorithmTag,
    /// Set when a later authentication attempt used an unrecognised identity
    /// proof; `strategy` and `algorithm` still describe only the previously
    /// authenticated saved pairing and are never overwritten or guessed (#1123).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unknown_attempt: bool,
}

impl SavedIdentityDetails {
    /// Whether either the strategy or algorithm is unrecognised by this build.
    pub const fn is_unknown(self) -> bool {
        matches!(self.strategy, IdentityStrategyTag::Unknown)
            || matches!(self.algorithm, IdentityAlgorithmTag::Unknown)
    }
}

/// Machine-local per-tier consent recorded for software-only ML-DSA-87 storage
/// (ADR-0116, Spec #1130).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct SoftwareTierConsentStatus {
    #[serde(default)]
    pub system: bool,
    #[serde(default)]
    pub file: bool,
}

/// Local identity record state read from disk without probing hardware or
/// prompting for credentials (Spec #1130, #1123).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LocalIdentityRecordState {
    /// No identity record exists yet (`"No identity created yet"`).
    Absent,
    /// A valid saved identity record exists and is usable.
    Present {
        kind: IdentityKindId,
        /// Actual storage location on this machine, leading the summary line.
        storage: String,
        /// Algorithm label shown in parentheses after `storage`.
        algorithm: String,
        /// Full 64-character lowercase hex fingerprint (or current pre-cutover fingerprint).
        fingerprint: String,
        /// Persistent protection warning populated ONLY for software alone on release builds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        software_warning: Option<String>,
    },
    /// The saved identity record exists but is corrupt or unreadable.
    Unreadable { detail: String },
    /// A saved identity exists, but cannot be used (e.g. permanent signing loss)
    /// until explicit recovery.
    Unusable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        storage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        algorithm: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
        detail: String,
    },
    /// The saved identity uses a format, strategy, or algorithm this build does
    /// not recognise.
    Unsupported {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
        message: String,
    },
}

impl LocalIdentityRecordState {
    /// Full fingerprint recorded on disk, when known.
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::Present { fingerprint, .. } => Some(fingerprint),
            Self::Unusable { fingerprint, .. } | Self::Unsupported { fingerprint, .. } => {
                fingerprint.as_deref()
            }
            Self::Absent | Self::Unreadable { .. } => None,
        }
    }
}

/// Voluntary strongest-upgrade offer computed for a working identity, keyed by
/// `(current_fingerprint, best_available)` for persistent dismissal (ADR-0116,
/// #1116, #1123).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityUpgradeOffer {
    pub current_fingerprint: String,
    pub best_available: IdentityKindId,
    /// Human-readable description of the strongest newly available storage + algorithm.
    pub target_label: String,
    /// CLI command that performs the voluntary upgrade.
    pub cli_command: String,
    /// Whether this exact `(current_fingerprint, best_available)` offer has been dismissed.
    #[serde(default)]
    pub dismissed: bool,
}

/// How a Server's identity key stands, as its Clients are told on its own
/// event stream.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityStanding {
    /// Opaque local review of the saved identity and trust records.
    #[serde(default)]
    pub review: Option<[u8; 32]>,
    pub backing: IdentityBacking,
    /// The software this machine's user allows a new key to be kept in.
    #[serde(default)]
    pub allow_software: Option<SoftwareFallbackTier>,
    /// Whether this Server is a release build, as it ships: a debug build,
    /// or one Cargo runs, keeps its key in a file and is warned of nothing.
    #[serde(default)]
    pub release_build: bool,
    #[serde(default)]
    pub blast_radius: IdentityBlastRadius,
    /// Why Serving, asked for as the Server started, could not start for
    /// want of its key, until it starts or the identity is started again.
    #[serde(default)]
    pub startup_serving_blocked: Option<IdentityKeyProblem>,
    /// Why the hardware refused the key for good while the Server ran, until
    /// the identity is replaced or started again.
    #[serde(default)]
    pub runtime_permanent_failure: Option<IdentityKeyProblem>,
    /// Saved local identity record state distinguishing absent, present,
    /// unreadable, unusable, and unsupported without probing hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<LocalIdentityRecordState>,
    /// Strongest voluntary upgrade available for the current working identity,
    /// with per-`(fingerprint, best_available)` persistent dismissal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_offer: Option<IdentityUpgradeOffer>,
    /// Machine-local per-tier software consent state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software_consent: Option<SoftwareTierConsentStatus>,
}

impl IdentityStanding {
    /// A saved key that needs attention before serving can be reviewed.
    /// A read error alone never proves permanent loss.
    pub fn saved_key_problem(&self) -> Option<IdentityKeyProblem> {
        let detail = match self.record.as_ref()? {
            LocalIdentityRecordState::Unreadable { detail }
            | LocalIdentityRecordState::Unusable { detail, .. } => detail,
            _ => return None,
        };
        Some(
            self.runtime_permanent_failure
                .clone()
                .or_else(|| self.startup_serving_blocked.clone())
                .unwrap_or_else(|| IdentityKeyProblem {
                    disposition: IdentityProblemDisposition::RemediationOnly,
                    hardware_backend: None,
                    cause: detail.clone(),
                    remediation: "Restore access to the saved identity and retry.".into(),
                    blast_radius: None,
                }),
        )
    }
}

/// How hardware answered whether it could keep a key now.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HardwareProbeStatus {
    /// The hardware, as its user knows it.
    pub backend: String,
    pub outcome: HardwareProbeOutcome,
    /// What stands in the way, where something does.
    #[serde(default)]
    pub cause: Option<String>,
    /// What its user can do about it, where there is anything.
    #[serde(default)]
    pub remediation: Option<String>,
}

/// Whether hardware could keep a key now.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareProbeOutcome {
    /// It could.
    Available,
    /// It is there, but something its user can put right stands in the way.
    FixableBlock,
    /// No hardware this Server can use is there.
    Unavailable,
    /// It did not answer, and may yet.
    Transient,
}

/// How a Server's identity key stands, as `GET /v1/server/identity` answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityStatus {
    pub backing: IdentityBacking,
    /// The software this machine's user allows a new key to be kept in.
    #[serde(default)]
    pub allow_software: Option<SoftwareFallbackTier>,
    /// The fingerprint of the software-backed key whose notice that hardware
    /// could keep it instead this machine's user dismissed.
    #[serde(default)]
    pub dismissed_software_notice_fingerprint: Option<String>,
    pub blast_radius: IdentityBlastRadius,
    /// The software store `SHAMAN_IDENTITY_STORE` names for software-only keys,
    /// where it names one: `system` or `file`.
    #[serde(default)]
    pub shaman_identity_store_override: Option<String>,
    /// How this machine's hardware answered, where it was asked.
    #[serde(default)]
    pub hardware_probe: Option<HardwareProbeStatus>,
    #[serde(default)]
    pub release_build: bool,
    /// The strongest software tier that could keep a new key on this machine,
    /// populated only when `probe` is requested, no key exists yet, this is a
    /// release build, and hardware is fallback-eligible. Local administration
    /// only — outside the held Pairing wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strongest_software_tier: Option<SoftwareFallbackTier>,
    /// Saved local identity record state distinguishing absent, present,
    /// unreadable, unusable, and unsupported without probing hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<LocalIdentityRecordState>,
    /// Strongest voluntary upgrade available for the current working identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_offer: Option<IdentityUpgradeOffer>,
    /// Machine-local per-tier software consent state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software_consent: Option<SoftwareTierConsentStatus>,
    /// Detailed post-quantum capability probe result returned when `probe=true`
    /// is asked over local administration (Spec #1130). Outside the held
    /// Pairing wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_probe: Option<PqCapabilityProbeStatus>,
}

/// Detailed post-quantum capability probe result returned by local
/// `GET /v1/server/identity?probe=true` for interactive first-use choosers
/// (Spec #1130). Local administration only — outside the held Pairing wire.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PqCapabilityProbeStatus {
    /// Hardware ML-DSA-87 is available; skip any chooser and prepare directly.
    HardwareMlDsa87 {
        storage_label: String,
        folded_summary: String,
    },
    /// Hardware ML-DSA-65 is available; skip any chooser and prepare directly.
    HardwareMlDsa65 {
        storage_label: String,
        folded_summary: String,
    },
    /// Hybrid P-256 + ML-DSA-65 is the strongest available choice (preselected
    /// without warning); optional secondary software-alone option behind a
    /// Cancel-default confirmation.
    HybridChoice {
        hybrid_storage_label: String,
        hardware_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        software_tier: Option<SoftwareFallbackTier>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        software_storage_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unavailable_summary: Option<String>,
        folded_summary: String,
    },
    /// Hardware and hybrid are confirmed unsupported; only software alone is
    /// available (opens on "Use software alone?" defaulting to explicit acceptance).
    SoftwareOnly {
        tier: SoftwareFallbackTier,
        storage_label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unavailable_summary: Option<String>,
        folded_summary: String,
    },
    /// Blocked by lock, permissions, timeout, or unknown support; offer
    /// remediation and retry without descending silently.
    Blocked {
        cause: String,
        remediation: String,
        folded_summary: String,
    },
}

/// Explicit strategy requested on local identity administration commands
/// (`--identity hardware|hybrid|software` or interactive first-use chooser).
/// Local administration only — outside the held Pairing wire.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityStrategyChoice {
    Hardware,
    Hybrid,
    Software,
}

impl std::fmt::Display for IdentityStrategyChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hardware => f.write_str("hardware"),
            Self::Hybrid => f.write_str("hybrid"),
            Self::Software => f.write_str("software"),
        }
    }
}

impl std::str::FromStr for IdentityStrategyChoice {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hardware" => Ok(Self::Hardware),
            "hybrid" => Ok(Self::Hybrid),
            "software" => Ok(Self::Software),
            other => Err(format!(
                "invalid identity strategy {other:?}: expected `hardware`, `hybrid` or `software`"
            )),
        }
    }
}

/// Optional explicit strategy/store requested on `POST /v1/server/identity/rotate`.
/// Local administration only — outside the held Pairing wire.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityRotateRequest {
    /// Opaque local review of the saved identity and trust records.
    #[serde(default)]
    pub review: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<IdentityStrategyChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software_store: Option<SoftwareFallbackTier>,
}

/// Optional explicit strategy/store requested on `POST /v1/server/identity/ensure`
/// to create a first-use identity without altering any existing working identity.
/// Local administration only — outside the held Pairing wire.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityEnsureRequest {
    /// Local interactive clients confirm before creation may resume serving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_serving: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<IdentityStrategyChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software_store: Option<SoftwareFallbackTier>,
}

/// What `POST /v1/server/identity/ensure` answers: the key in place now,
/// whether one was newly created at first use, and any weaker-choice warning.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityEnsureAnswer {
    pub status: IdentityStatus,
    #[serde(default)]
    pub created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// What `GET /v1/server/identity` is asked.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityStatusQuery {
    /// Whether this machine's hardware is asked whether it could keep a key
    /// now: a light check, which changes nothing.
    #[serde(default)]
    pub probe: bool,
}

/// Allows a new identity key to be kept in the software `tier` where no
/// hardware can keep it, on this machine alone.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityFallbackRequest {
    /// Separately authorised resumption of previously enabled serving.
    #[serde(default)]
    pub resume_serving: bool,
    pub tier: SoftwareFallbackTier,
}

/// Dismisses, for good, the voluntary upgrade notice for `(fingerprint, best_available)`
/// (or legacy software-backed notice for `fingerprint` alone when `best_available` is omitted).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityNoticeDismissal {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_available: Option<IdentityKindId>,
}

/// What replacing or starting again without a Server's identity ended.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityCleared {
    #[serde(default)]
    pub peers_cleared: u64,
    #[serde(default)]
    pub remotes_cleared: u64,
    #[serde(default)]
    pub relay_logins_cleared: u64,
    /// How many Remotes were asked to forget this Server under its old key.
    #[serde(default)]
    pub remote_withdrawals_attempted: u64,
    /// How many Relays were asked to forget this Server's Login there under
    /// its old key.
    #[serde(default)]
    pub relay_forgets_attempted: u64,
}

/// What `POST /v1/server/identity/rotate` answers: the key in place now,
/// the one it replaced, and what that ended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityRotateAnswer {
    pub status: IdentityStatus,
    #[serde(default)]
    pub old_fingerprint: Option<String>,
    pub cleared: IdentityCleared,
    /// Optional warning emitted when an explicit `--identity` override chose a
    /// weaker strategy or software-only storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// What `POST /v1/server/identity/reset` answers: how the identity stands,
/// with no key, the one let go of, and what that ended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityResetAnswer {
    pub status: IdentityStatus,
    #[serde(default)]
    pub old_fingerprint: Option<String>,
    pub cleared: IdentityCleared,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disposition_or_tier_a_newer_server_names_reads_as_unknown() {
        let problem: IdentityKeyProblem = serde_json::from_value(serde_json::json!({
            "disposition": { "kind": "keep_it_on_a_token", "token": "yubikey" },
            "cause": "no token",
        }))
        .unwrap();
        assert_eq!(problem.disposition, IdentityProblemDisposition::Unknown);
        assert_eq!(problem.remediation, "");

        let eligible: IdentityProblemDisposition = serde_json::from_value(serde_json::json!({
            "kind": "fallback_eligible",
            "strongest_software_tier": "enclave_file",
        }))
        .unwrap();
        assert_eq!(
            eligible,
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::Unknown
            }
        );
    }

    #[test]
    fn a_problem_travels_as_its_kind_and_words() {
        let problem = IdentityKeyProblem {
            disposition: IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::System,
            },
            hardware_backend: Some("TPM 2.0".to_owned()),
            cause: "no TPM 2.0 is available here".to_owned(),
            remediation: "Turn it on.".to_owned(),
            blast_radius: None,
        };
        assert_eq!(
            serde_json::to_value(&problem).unwrap(),
            serde_json::json!({
                "disposition": {
                    "kind": "fallback_eligible",
                    "strongest_software_tier": "system",
                },
                "hardware_backend": "TPM 2.0",
                "cause": "no TPM 2.0 is available here",
                "remediation": "Turn it on.",
            })
        );
    }

    #[test]
    fn saved_identity_details_preserve_unknown_future_tags() {
        let parsed: SavedIdentityDetails = serde_json::from_value(serde_json::json!({
            "strategy": "quantum_hsm_v2",
            "algorithm": "slh_dsa_256f",
        }))
        .unwrap();
        assert_eq!(parsed.strategy, IdentityStrategyTag::Unknown);
        assert_eq!(parsed.algorithm, IdentityAlgorithmTag::Unknown);
        assert!(parsed.is_unknown());
    }

    #[test]
    fn dismissal_is_backward_compatible_and_preserves_best_available() {
        let legacy: IdentityNoticeDismissal =
            serde_json::from_value(serde_json::json!({ "fingerprint": "ab".repeat(32) })).unwrap();
        assert_eq!(legacy.best_available, None);

        let pq = IdentityNoticeDismissal {
            fingerprint: "cd".repeat(32),
            best_available: Some(IdentityKindId::HardwareMlDsa87),
        };
        let encoded = serde_json::to_value(&pq).unwrap();
        let round_trip: IdentityNoticeDismissal = serde_json::from_value(encoded).unwrap();
        assert_eq!(round_trip, pq);
    }
}
