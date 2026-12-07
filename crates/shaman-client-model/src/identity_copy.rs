//! Canonical ADR-0096 identity key risk disclosures shared by CLI, TUI, and
//! desktop surfaces.
//!
//! Keeping these strings in `shaman-client-model` guarantees every surface
//! presents the exact same risk disclosure before allowing a software-backed
//! Server identity key.

use shaman_protocol::SoftwareFallbackTier;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_helpers_map_each_software_tier_to_canonical_copy() {
        assert_eq!(risk_for_tier(SoftwareFallbackTier::System), SYSTEM_RISK);
        assert_eq!(risk_for_tier(SoftwareFallbackTier::File), FILE_RISK);
        assert_eq!(risk_for_tier(SoftwareFallbackTier::Unknown), FILE_RISK);
        assert_eq!(wsl_risk_for_tier(SoftwareFallbackTier::System), SYSTEM_RISK);
        assert_eq!(wsl_risk_for_tier(SoftwareFallbackTier::File), WSL_FILE_RISK);
        assert!(WSL_FILE_RISK.contains("virtual disk"));
    }
}
