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

/// How a Server's identity key stands, as its Clients are told on its own
/// event stream.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityStanding {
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
    /// The one store `SHAMAN_IDENTITY_STORE` names a new key be kept in,
    /// where it names one: `hardware`, `system` or `file`.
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
    pub tier: SoftwareFallbackTier,
}

/// Dismisses, for good, the notice that hardware could keep the
/// software-backed key whose fingerprint this is instead.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IdentityNoticeDismissal {
    pub fingerprint: String,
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
}
