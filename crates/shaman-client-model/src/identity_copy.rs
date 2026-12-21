//! Canonical identity copy, local/remote status formatting, and risk
//! disclosures shared by CLI, TUI, desktop, and thin-client/iOS surfaces
//! (ADR-0096, ADR-0115, ADR-0116, Spec #1130, #1116, #1123).
//!
//! Keeping these strings and pure formatters in `shaman-client-model` guarantees
//! every client describes local custody, attributed remote claims, unknown
//! identities, software-only warnings, and replacement costs identically.

use shaman_protocol::{
    IdentityBacking, IdentityBlastRadius, IdentityStanding, IdentityStrategyTag,
    IdentityUpgradeOffer, LocalIdentityRecordState, SavedIdentityDetails, SoftwareFallbackTier,
};

/// Shown when a saved or presented identity uses a format, strategy, or
/// algorithm this installation does not recognise (Spec #1130, #1123).
pub const UNKNOWN_IDENTITY_MESSAGE: &str =
    "Update Shaman on this machine to recognise this identity.";

/// Shown ONLY when no local identity record exists yet on disk (Spec #1130, #1123).
pub const NO_IDENTITY_CREATED_YET: &str = "No identity created yet";

/// Plain-English explanation shown before confirming a voluntary identity
/// replacement or upgrade (ADR-0116, #1116, #1123).
pub const REPLACEMENT_COST_EXPLANATION: &str = "Replacing this machine's identity ends existing \
     pairings and relay logins; you will need to pair devices and log in to relays again. \
     Peer-owned work is removed. Local sessions, settings, relay addresses, pins and serving preferences are kept. Restore pairings in the terminal.";

pub const CHANGED_REVIEW: &str = "Identity or access changed. Close and review again.";

pub fn replacement_target(standing: &IdentityStanding) -> Option<String> {
    if matches!(
        standing.record,
        Some(LocalIdentityRecordState::Unusable { .. })
    ) {
        return Some(
            if standing.release_build {
                "using the strongest available protection (software only with your consent)"
            } else {
                "in an owner-only software file"
            }
            .into(),
        );
    }
    standing
        .upgrade_offer
        .as_ref()
        .map(|o| o.target_label.clone())
}

pub fn reviewed_protection(standing: &IdentityStanding) -> String {
    let shown = describe_local_standing(standing);
    match shown.fingerprint {
        Some(fp) => format!("{} · {fp}", shown.summary),
        None => shown.summary,
    }
}

/// Plain-English warning surfaced for compromised users whenever an identity is
/// replaced, recovered, or reset (ADR-0116, #1116).
pub const LINGERING_AUTHORITY_WARNING: &str = "Other machines and relays that were offline or \
     missed cleanup can retain old peer, remote, and relay login entries indefinitely. Making a \
     fresh pairing or logging in again under a new fingerprint does not revoke those old records, \
     and anyone able to prove the old identity can still exercise remaining trust there. If you \
     suspect compromise, remove surviving old peer, remote, and relay login entries on those \
     machines and relays.";

/// What allowing the platform credential store risks, said before it is.
pub const SYSTEM_RISK: &str = "Using the platform credential store keeps the key out of \
                               backups, but it is loaded into memory and can be read by \
                               same-user processes.";

/// What allowing an owner-only file risks, said before it is.
pub const FILE_RISK: &str = "Using an owner-only file stores the plaintext private key on \
                             disk in the data directory; it can travel with backups, \
                             synced directories, and copies.";

/// What allowing an owner-only file inside a WSL2 distribution risks, noting
/// the distro's data directory and virtual disk (Spec #1034 Section 5).
pub const WSL_FILE_RISK: &str = "Using an owner-only file stores the plaintext private key on \
                                 disk in this distro's data directory (its virtual disk); it \
                                 can travel with backups, synced directories, and copies.";

/// Canonical ADR-0096 risk disclosure for `tier`.
pub const fn risk_for_tier(tier: SoftwareFallbackTier) -> &'static str {
    match tier {
        SoftwareFallbackTier::System => SYSTEM_RISK,
        SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => FILE_RISK,
    }
}

/// Canonical ADR-0096 risk disclosure for a WSL2 distro's `tier`.
pub const fn wsl_risk_for_tier(tier: SoftwareFallbackTier) -> &'static str {
    match tier {
        SoftwareFallbackTier::System => SYSTEM_RISK,
        SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => WSL_FILE_RISK,
    }
}

/// How a paired peer's or remote's saved identity is shown in its details view
/// (offline-capable, attributed to that machine, never rated or warned).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavedIdentityDisplay {
    /// Algorithm proved at authentication, e.g. `"ML-DSA-87"` or `"P-256 with ML-DSA-65"`.
    /// `None` when the saved algorithm is unrecognised.
    pub algorithm: Option<&'static str>,
    /// Storage claim attributed to the other machine, or [`UNKNOWN_IDENTITY_MESSAGE`]
    /// when either strategy or algorithm is unrecognised.
    pub storage_claim: &'static str,
    /// True when this installation cannot recognise the saved strategy or algorithm.
    pub unknown: bool,
    /// Populated when an unsupported proof attempt occurred against this pairing:
    /// separates and explicitly labels the previously authenticated saved pairing
    /// details beside the failed-attempt message (#1123).
    pub failed_attempt: Option<FailedAttemptWithSavedDetails>,
}

/// Formats saved authenticated identity details for a paired peer or remote
/// (Spec #1130 "Replacement and display", #1123).
///
/// Always attributes storage claims to the other machine ("This machine reports…")
/// and never produces badges, ratings, or warnings.
pub fn describe_saved_identity(details: &SavedIdentityDetails) -> SavedIdentityDisplay {
    let base = describe_saved_identity_base(details);
    let failed_attempt = details
        .unknown_attempt
        .then(|| describe_unknown_attempt_preserving_saved(Some(details)));
    SavedIdentityDisplay {
        failed_attempt,
        ..base
    }
}

const fn describe_saved_identity_base(details: &SavedIdentityDetails) -> SavedIdentityDisplay {
    if details.is_unknown() {
        return SavedIdentityDisplay {
            algorithm: details.algorithm.display_name(),
            storage_claim: UNKNOWN_IDENTITY_MESSAGE,
            unknown: true,
            failed_attempt: None,
        };
    }
    let storage_claim = match details.strategy {
        IdentityStrategyTag::Hardware => "This machine reports keeping its key in hardware.",
        IdentityStrategyTag::Hybrid => {
            "This machine reports splitting its key between hardware and software."
        }
        IdentityStrategyTag::Software => "This machine reports keeping its key in software.",
        IdentityStrategyTag::Unknown => UNKNOWN_IDENTITY_MESSAGE,
    };
    SavedIdentityDisplay {
        algorithm: details.algorithm.display_name(),
        storage_claim,
        unknown: false,
        failed_attempt: None,
    }
}

/// Separates a failed authentication attempt (for instance with an unrecognised
/// strategy) from the previously authenticated saved pairing details so a failed
/// proof never replaces or guesses the saved record (#1123).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailedAttemptWithSavedDetails {
    /// Labelled details belonging strictly to the previously authenticated saved pairing.
    pub saved_pairing_label: Option<String>,
    /// Message for the failed authentication attempt.
    pub failed_attempt_message: &'static str,
}

/// Formats an unrecognised-identity authentication failure beside any previously
/// authenticated saved pairing details without overwriting or guessing them.
pub fn describe_unknown_attempt_preserving_saved(
    saved: Option<&SavedIdentityDetails>,
) -> FailedAttemptWithSavedDetails {
    let saved_pairing_label = saved.map(|details| {
        let shown = describe_saved_identity_base(details);
        match shown.algorithm {
            Some(alg) if !shown.unknown => {
                format!("Saved pairing: {alg} · {}", shown.storage_claim)
            }
            _ => format!("Saved pairing: {}", shown.storage_claim),
        }
    });
    FailedAttemptWithSavedDetails {
        saved_pairing_label,
        failed_attempt_message: UNKNOWN_IDENTITY_MESSAGE,
    }
}

/// High-level local identity record classification for quiet persistent display.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalIdentityDisplayState {
    Absent,
    Present,
    Unreadable,
    Unusable,
    Unsupported,
}

/// Persistent local identity presentation shared by CLI, TUI, and desktop
/// settings (Spec #1130, #1123).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalIdentityDisplay {
    pub state: LocalIdentityDisplayState,
    /// Primary quiet status line leading with actual storage then algorithm in
    /// parentheses, e.g. `"In the Secure Enclave (ML-DSA-87)"`, or
    /// `"No identity created yet"` when absent.
    pub summary: String,
    /// Secondary detail for unreadable or unusable records.
    pub detail: Option<String>,
    /// Complete fingerprint (never abbreviated in local details), when known.
    pub fingerprint: Option<String>,
    /// Persistent protection warning ONLY for software alone on release builds.
    /// Always `None` for hardware and hybrid.
    pub software_warning: Option<String>,
}

/// Formats a [`LocalIdentityRecordState`] for quiet persistent display.
pub fn describe_local_record(record: &LocalIdentityRecordState) -> LocalIdentityDisplay {
    match record {
        LocalIdentityRecordState::Absent => LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Absent,
            summary: NO_IDENTITY_CREATED_YET.to_owned(),
            detail: None,
            fingerprint: None,
            software_warning: None,
        },
        LocalIdentityRecordState::Present {
            storage,
            algorithm,
            fingerprint,
            software_warning,
            ..
        } => LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Present,
            summary: format!("{storage} ({algorithm})"),
            detail: None,
            fingerprint: Some(fingerprint.clone()),
            software_warning: software_warning.clone(),
        },
        LocalIdentityRecordState::Unreadable { detail } => LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Unreadable,
            summary: "Saved identity record cannot be read".to_owned(),
            detail: Some(detail.clone()),
            fingerprint: None,
            software_warning: None,
        },
        LocalIdentityRecordState::Unusable {
            storage,
            algorithm,
            fingerprint,
            detail,
        } => {
            let summary = match (storage, algorithm) {
                (Some(storage), Some(algorithm)) => {
                    format!("{storage} ({algorithm}) — cannot be used")
                }
                _ => "Identity cannot be used".to_owned(),
            };
            LocalIdentityDisplay {
                state: LocalIdentityDisplayState::Unusable,
                summary,
                detail: Some(detail.clone()),
                fingerprint: fingerprint.clone(),
                software_warning: None,
            }
        }
        LocalIdentityRecordState::Unsupported {
            fingerprint,
            message,
        } => LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Unsupported,
            summary: if message.is_empty() {
                UNKNOWN_IDENTITY_MESSAGE.to_owned()
            } else {
                message.clone()
            },
            detail: None,
            fingerprint: fingerprint.clone(),
            software_warning: None,
        },
    }
}

/// Formats an [`IdentityStanding`] for quiet persistent local display, preferring
/// its structured [`LocalIdentityRecordState`] when present and falling back to
/// pre-cutover [`IdentityBacking`] otherwise.
pub fn describe_local_standing(standing: &IdentityStanding) -> LocalIdentityDisplay {
    if let Some(record) = &standing.record {
        return describe_local_record(record);
    }
    if let Some(problem) = &standing.runtime_permanent_failure {
        return LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Unusable,
            summary: "Identity cannot be used".to_owned(),
            detail: Some(problem.cause.clone()),
            fingerprint: standing.backing.fingerprint().map(str::to_owned),
            software_warning: None,
        };
    }
    match &standing.backing {
        IdentityBacking::None => LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Absent,
            summary: NO_IDENTITY_CREATED_YET.to_owned(),
            detail: None,
            fingerprint: None,
            software_warning: None,
        },
        IdentityBacking::Hardware {
            backend,
            fingerprint,
        } => LocalIdentityDisplay {
            state: LocalIdentityDisplayState::Present,
            summary: format!("In the {backend}"),
            detail: None,
            fingerprint: Some(fingerprint.clone()),
            software_warning: None,
        },
        IdentityBacking::Software {
            tier, fingerprint, ..
        } => {
            let location = match tier {
                SoftwareFallbackTier::System => "In the platform credential store alone",
                SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => {
                    "In an owner-only file alone"
                }
            };
            LocalIdentityDisplay {
                state: LocalIdentityDisplayState::Present,
                summary: location.to_owned(),
                detail: None,
                fingerprint: Some(fingerprint.clone()),
                software_warning: standing
                    .release_build
                    .then(|| risk_for_tier(*tier).to_owned()),
            }
        }
    }
}

/// Concise voluntary upgrade line offered alongside local identity status.
pub fn upgrade_offer_summary(offer: &IdentityUpgradeOffer) -> String {
    format!("Stronger identity available: {}", offer.target_label)
}

/// Counts what replacing or resetting a server identity ends, e.g.
/// `"2 peers, 1 remote and 3 relay logins"`.
pub fn blast_radius_summary(radius: IdentityBlastRadius) -> String {
    let counted = |count: u64, noun: &str| {
        if count == 1 {
            format!("1 {noun}")
        } else {
            format!("{count} {noun}s")
        }
    };
    format!(
        "{}, {} and {}",
        counted(radius.peers, "peer"),
        counted(radius.remotes, "remote"),
        counted(radius.relay_logins, "relay login")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{IdentityAlgorithmTag, IdentityKindId};

    #[test]
    fn risk_helpers_map_each_software_tier_to_canonical_copy() {
        assert_eq!(risk_for_tier(SoftwareFallbackTier::System), SYSTEM_RISK);
        assert_eq!(risk_for_tier(SoftwareFallbackTier::File), FILE_RISK);
        assert_eq!(risk_for_tier(SoftwareFallbackTier::Unknown), FILE_RISK);
        assert_eq!(wsl_risk_for_tier(SoftwareFallbackTier::System), SYSTEM_RISK);
        assert_eq!(wsl_risk_for_tier(SoftwareFallbackTier::File), WSL_FILE_RISK);
        assert!(WSL_FILE_RISK.contains("virtual disk"));
    }

    #[test]
    fn remote_claims_are_attributed_and_unknown_identities_request_local_update() {
        let hw = describe_saved_identity(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Hardware,
            algorithm: IdentityAlgorithmTag::MlDsa87,
            unknown_attempt: false,
        });
        assert_eq!(hw.algorithm, Some("ML-DSA-87"));
        assert_eq!(
            hw.storage_claim,
            "This machine reports keeping its key in hardware."
        );
        assert!(!hw.unknown);

        let hybrid = describe_saved_identity(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Hybrid,
            algorithm: IdentityAlgorithmTag::MlDsa65EcdsaP256Sha512,
            unknown_attempt: false,
        });
        assert_eq!(hybrid.algorithm, Some("P-256 with ML-DSA-65"));
        assert_eq!(
            hybrid.storage_claim,
            "This machine reports splitting its key between hardware and software."
        );
        assert!(!hybrid.unknown);

        let sw = describe_saved_identity(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Software,
            algorithm: IdentityAlgorithmTag::MlDsa87,
            unknown_attempt: false,
        });
        assert_eq!(
            sw.storage_claim,
            "This machine reports keeping its key in software."
        );
        assert!(!sw.unknown);

        let unknown = describe_saved_identity(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Unknown,
            algorithm: IdentityAlgorithmTag::MlDsa87,
            unknown_attempt: false,
        });
        assert_eq!(unknown.storage_claim, UNKNOWN_IDENTITY_MESSAGE);
        assert!(unknown.unknown);

        let failed = describe_unknown_attempt_preserving_saved(Some(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Hardware,
            algorithm: IdentityAlgorithmTag::MlDsa87,
            unknown_attempt: false,
        }));
        assert_eq!(failed.failed_attempt_message, UNKNOWN_IDENTITY_MESSAGE);
        assert_eq!(
            failed.saved_pairing_label.as_deref(),
            Some("Saved pairing: ML-DSA-87 · This machine reports keeping its key in hardware.")
        );

        let preserved = describe_saved_identity(&SavedIdentityDetails {
            strategy: IdentityStrategyTag::Hardware,
            algorithm: IdentityAlgorithmTag::MlDsa87,
            unknown_attempt: true,
        });
        let attempt = preserved
            .failed_attempt
            .expect("unknown_attempt preserves saved pairing details");
        assert_eq!(attempt.failed_attempt_message, UNKNOWN_IDENTITY_MESSAGE);
        assert_eq!(
            attempt.saved_pairing_label.as_deref(),
            Some("Saved pairing: ML-DSA-87 · This machine reports keeping its key in hardware.")
        );
    }

    #[test]
    fn local_record_distinguishes_absent_present_unreadable_unusable_unsupported_and_warns_only_software()
     {
        let absent = describe_local_record(&LocalIdentityRecordState::Absent);
        assert_eq!(absent.state, LocalIdentityDisplayState::Absent);
        assert_eq!(absent.summary, NO_IDENTITY_CREATED_YET);
        assert_eq!(absent.software_warning, None);

        let hybrid = describe_local_record(&LocalIdentityRecordState::Present {
            kind: IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
            storage: "Split between the TPM and Windows credential store".to_owned(),
            algorithm: "P-256 with ML-DSA-65".to_owned(),
            fingerprint: "ab".repeat(32),
            software_warning: None,
        });
        assert_eq!(
            hybrid.summary,
            "Split between the TPM and Windows credential store (P-256 with ML-DSA-65)"
        );
        assert_eq!(hybrid.software_warning, None);

        let software = describe_local_record(&LocalIdentityRecordState::Present {
            kind: IdentityKindId::SoftwareMlDsa87,
            storage: "In the login keychain alone".to_owned(),
            algorithm: "ML-DSA-87".to_owned(),
            fingerprint: "cd".repeat(32),
            software_warning: Some("Keys may be extracted.".to_owned()),
        });
        assert_eq!(software.summary, "In the login keychain alone (ML-DSA-87)");
        assert!(software.software_warning.is_some());

        let unreadable = describe_local_record(&LocalIdentityRecordState::Unreadable {
            detail: "invalid JSON".to_owned(),
        });
        assert_eq!(unreadable.state, LocalIdentityDisplayState::Unreadable);
        assert_ne!(unreadable.summary, NO_IDENTITY_CREATED_YET);

        let unusable = describe_local_record(&LocalIdentityRecordState::Unusable {
            storage: Some("In the Secure Enclave".to_owned()),
            algorithm: Some("ML-DSA-87".to_owned()),
            fingerprint: Some("ef".repeat(32)),
            detail: "hardware refused the key".to_owned(),
        });
        assert_eq!(unusable.state, LocalIdentityDisplayState::Unusable);
        assert_ne!(unusable.summary, NO_IDENTITY_CREATED_YET);

        let unsupported = describe_local_record(&LocalIdentityRecordState::Unsupported {
            fingerprint: None,
            message: UNKNOWN_IDENTITY_MESSAGE.to_owned(),
        });
        assert_eq!(unsupported.state, LocalIdentityDisplayState::Unsupported);
        assert_eq!(unsupported.summary, UNKNOWN_IDENTITY_MESSAGE);
    }
}
