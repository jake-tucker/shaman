//! What this machine's user has said of keeping its Server's identity key
//! in software (ADR-0096): kept in its data directory, owner-only, and never
//! in a Config Document, which may be synced to machines that have hardware
//! to keep a key in.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use shaman_identity::{Fingerprint, IdentityKind};

use crate::runtime::{protect_current_user_file, replace_private_file};

/// The file in a data directory that holds its [`IdentityPolicy`].
const POLICY_FILE: &str = "server-identity-policy.json";

/// Software a Server's user may let a new identity key be kept in where no
/// hardware can keep it, each with risks of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SoftwareFallbackTier {
    /// The platform credential store, from which the key can be read by
    /// what the store admits, and into memory.
    System,
    /// An owner-only file in the data directory, which travels with its
    /// backups and copies.
    File,
}

impl TryFrom<crate::protocol::SoftwareFallbackTier> for SoftwareFallbackTier {
    type Error = anyhow::Error;

    fn try_from(tier: crate::protocol::SoftwareFallbackTier) -> Result<Self> {
        match tier {
            crate::protocol::SoftwareFallbackTier::System => Ok(Self::System),
            crate::protocol::SoftwareFallbackTier::File => Ok(Self::File),
            crate::protocol::SoftwareFallbackTier::Unknown => Err(anyhow::anyhow!(
                "this Shaman knows no such software to keep a key in"
            )),
        }
    }
}

impl From<SoftwareFallbackTier> for crate::protocol::SoftwareFallbackTier {
    fn from(tier: SoftwareFallbackTier) -> Self {
        match tier {
            SoftwareFallbackTier::System => Self::System,
            SoftwareFallbackTier::File => Self::File,
        }
    }
}

impl std::fmt::Display for SoftwareFallbackTier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::System => "system",
            Self::File => "file",
        })
    }
}

/// What this machine's user has said of keeping its identity key in
/// software. Every field defaults, and a field a later Shaman adds is kept
/// as it is, so either reads what the other writes.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct IdentityPolicy {
    /// The software a new key may be kept in where no hardware can keep it:
    /// none, unless its user has said so. It says nothing of a key already
    /// kept.
    pub(crate) allow_software: Option<SoftwareFallbackTier>,
    /// The fingerprint of the software-backed key whose notice that hardware
    /// could keep it instead its user dismissed.
    pub(crate) dismissed_software_notice_fingerprint: Option<String>,
    /// Whatever else a later Shaman keeps here, kept as it is.
    #[serde(flatten)]
    pub(crate) later: serde_json::Map<String, serde_json::Value>,
}

impl IdentityPolicy {
    /// Where the policy of the Server whose data directory is `data_dir` is
    /// kept.
    pub(crate) fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(POLICY_FILE)
    }

    /// The policy kept in `data_dir`: the default where none is. One there
    /// that cannot be read fails, and is never taken for the default.
    pub(crate) fn read(data_dir: &Path) -> Result<Self> {
        let path = Self::path(data_dir);
        match fs::read(&path) {
            Ok(policy) => {
                protect_current_user_file(&path)?;
                serde_json::from_slice(&policy)
                    .with_context(|| format!("read server identity policy {path:?}"))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("read server identity policy {path:?}"))
            }
        }
    }

    /// Changes the policy kept in `data_dir` as `change` says, keeping it
    /// again.
    pub(crate) fn change(data_dir: &Path, change: impl FnOnce(&mut Self)) -> Result<()> {
        let mut policy = Self::read(data_dir)?;
        change(&mut policy);
        policy.write(data_dir)
    }

    /// Keeps the policy in `data_dir`, owner-only, replacing what was there
    /// whole or not at all, and for good.
    pub(crate) fn write(&self, data_dir: &Path) -> Result<()> {
        let path = Self::path(data_dir);
        let mut encoded =
            serde_json::to_vec_pretty(self).context("encode server identity policy")?;
        encoded.push(b'\n');
        replace_private_file(&path, &encoded)
            .with_context(|| format!("write server identity policy {path:?}"))
    }
}

/// Persisted serialization tag for one of the four canonical post-quantum
/// identity rows (ADR-0115, ADR-0116).
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub(crate) enum IdentityKindTag {
    #[serde(rename = "hardware_ml_dsa_87")]
    HardwareMlDsa87,
    #[serde(rename = "hardware_ml_dsa_65")]
    HardwareMlDsa65,
    #[serde(rename = "hybrid_ml_dsa_65_ecdsa_p256_sha512")]
    HybridMlDsa65EcdsaP256Sha512,
    #[serde(rename = "software_ml_dsa_87")]
    SoftwareMlDsa87,
}

#[cfg_attr(not(test), allow(dead_code))]
impl IdentityKindTag {
    /// Converts a canonical [`IdentityKind`] into its persisted tag.
    pub(crate) const fn from_kind(kind: IdentityKind) -> Self {
        match kind {
            IdentityKind::HardwareMlDsa87 => Self::HardwareMlDsa87,
            IdentityKind::HardwareMlDsa65 => Self::HardwareMlDsa65,
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => Self::HybridMlDsa65EcdsaP256Sha512,
            IdentityKind::SoftwareMlDsa87 => Self::SoftwareMlDsa87,
        }
    }

    /// Converts this persisted tag back into its canonical [`IdentityKind`].
    pub(crate) const fn into_kind(self) -> IdentityKind {
        match self {
            Self::HardwareMlDsa87 => IdentityKind::HardwareMlDsa87,
            Self::HardwareMlDsa65 => IdentityKind::HardwareMlDsa65,
            Self::HybridMlDsa65EcdsaP256Sha512 => IdentityKind::HybridMlDsa65EcdsaP256Sha512,
            Self::SoftwareMlDsa87 => IdentityKind::SoftwareMlDsa87,
        }
    }

    /// Preference strength rank matching first-use order:
    /// hardware ML-DSA-87 > hardware ML-DSA-65 > hybrid > software ML-DSA-87.
    pub(crate) const fn strength_rank(self) -> u8 {
        match self {
            Self::HardwareMlDsa87 => 4,
            Self::HardwareMlDsa65 => 3,
            Self::HybridMlDsa65EcdsaP256Sha512 => 2,
            Self::SoftwareMlDsa87 => 1,
        }
    }
}

impl From<IdentityKind> for IdentityKindTag {
    fn from(kind: IdentityKind) -> Self {
        Self::from_kind(kind)
    }
}

impl From<IdentityKindTag> for IdentityKind {
    fn from(tag: IdentityKindTag) -> Self {
        tag.into_kind()
    }
}

/// Machine-local, per-tier consent for keeping a new software-only ML-DSA-87
/// identity key (ADR-0116).
///
/// Each tier (`system` and `file`) is granted and revoked independently.
/// Consenting to `system` never cascades to `file`, and revoking consent never
/// invalidates an already-created working identity.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct SoftwareTierConsent {
    /// Whether this machine's user consented to keeping a software-only key in
    /// the platform credential store.
    pub(crate) system: bool,
    /// Whether this machine's user consented to keeping a software-only key in
    /// an owner-only plaintext file in the data directory.
    pub(crate) file: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
impl SoftwareTierConsent {
    /// Returns whether consent is recorded for `tier`.
    pub(crate) const fn is_allowed(self, tier: SoftwareFallbackTier) -> bool {
        match tier {
            SoftwareFallbackTier::System => self.system,
            SoftwareFallbackTier::File => self.file,
        }
    }

    /// Grants consent for `tier` alone, without affecting the other tier.
    pub(crate) fn grant(&mut self, tier: SoftwareFallbackTier) {
        match tier {
            SoftwareFallbackTier::System => self.system = true,
            SoftwareFallbackTier::File => self.file = true,
        }
    }

    /// Revokes consent for `tier` alone, without affecting the other tier.
    pub(crate) fn revoke(&mut self, tier: SoftwareFallbackTier) {
        match tier {
            SoftwareFallbackTier::System => self.system = false,
            SoftwareFallbackTier::File => self.file = false,
        }
    }
}

/// One persistently dismissed voluntary upgrade notice, keyed by both the
/// current identity's full 64-hex fingerprint and the strongest newly
/// available upgrade kind (ADR-0116, #1116).
///
/// Dismissing `hybrid` still allows a later notice when `hardware_ml_dsa_65` or
/// `hardware_ml_dsa_87` becomes available.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct DismissedUpgradeNotice {
    /// Full 64-character lowercase hex fingerprint of the working identity.
    pub(crate) fingerprint: String,
    /// The strongest upgrade kind whose notice was dismissed for `fingerprint`.
    pub(crate) best_available: IdentityKindTag,
}

/// Machine-local post-quantum identity policy persisted in
/// `data_dir/server-identity-policy.json` (ADR-0116).
///
/// - Never stored in a synced Config Document.
/// - Per-tier software consent persists across identity resets and is
///   separately revocable.
/// - Pre-break `allow_software` fields are ignored by construction so legacy
///   P-256 fallback consent never carries over to post-quantum identities.
/// - Unknown future fields are preserved in `later`.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct PqIdentityPolicy {
    /// Per-tier software-only consent for future key creation.
    pub(crate) software_consent: SoftwareTierConsent,
    /// Voluntary upgrade notices dismissed for a specific `(fingerprint, best_available)` pair.
    pub(crate) dismissed_upgrades: Vec<DismissedUpgradeNotice>,
    /// Unknown fields written by a newer Shaman, preserved verbatim.
    #[serde(flatten)]
    pub(crate) later: serde_json::Map<String, serde_json::Value>,
}

/// Pre-break ADR-0096 policy keys that must be stripped when writing
/// [`PqIdentityPolicy`] so legacy P-256 fallback consent is never re-emitted.
const LEGACY_POLICY_KEYS: [&str; 2] = ["allow_software", "dismissed_software_notice_fingerprint"];

#[cfg_attr(not(test), allow(dead_code))]
impl PqIdentityPolicy {
    /// Where the policy for `data_dir` lives.
    pub(crate) fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(POLICY_FILE)
    }

    /// Removes pre-break ADR-0096 legacy keys from `later` while preserving
    /// genuinely unknown future fields.
    pub(crate) fn strip_legacy_fields(&mut self) {
        for key in LEGACY_POLICY_KEYS {
            self.later.remove(key);
        }
    }

    /// Reads the machine-local policy from `data_dir`.
    ///
    /// Returns the default (no consent, no dismissals) only when the file does
    /// not exist. Corrupt or unreadable files fail closed and are never treated
    /// as the default.
    pub(crate) fn read(data_dir: &Path) -> Result<Self> {
        let path = Self::path(data_dir);
        match fs::read(&path) {
            Ok(bytes) => {
                protect_current_user_file(&path)?;
                let mut policy: Self = serde_json::from_slice(&bytes)
                    .with_context(|| format!("read server identity policy {path:?}"))?;
                policy.strip_legacy_fields();
                policy.validate(&path)?;
                Ok(policy)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("read server identity policy {path:?}"))
            }
        }
    }

    /// Validates persisted invariants (strict 64-hex fingerprints in dismissal entries).
    fn validate(&self, path: &Path) -> Result<()> {
        for dismissed in &self.dismissed_upgrades {
            Fingerprint::from_hex(&dismissed.fingerprint).with_context(|| {
                format!(
                    "read server identity policy {path:?}: invalid dismissed upgrade fingerprint"
                )
            })?;
        }
        Ok(())
    }

    /// Writes this policy atomically, owner-only, using [`replace_private_file`].
    pub(crate) fn write(&self, data_dir: &Path) -> Result<()> {
        self.write_with(data_dir, replace_private_file)
    }

    /// Writes this policy atomically, owner-only, using an injectable writer
    /// (for disk failure tests). Strips any pre-break legacy keys before writing.
    pub(crate) fn write_with(
        &self,
        data_dir: &Path,
        write_file: impl FnOnce(&Path, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let path = Self::path(data_dir);
        let mut cleaned = self.clone();
        cleaned.strip_legacy_fields();
        let mut encoded =
            serde_json::to_vec_pretty(&cleaned).context("encode server identity policy")?;
        encoded.push(b'\n');
        write_file(&path, &encoded)
            .with_context(|| format!("write server identity policy {path:?}"))
    }

    /// Reads, mutates, and atomically persists this policy using `write_file`.
    pub(crate) fn change_with(
        data_dir: &Path,
        write_file: impl FnOnce(&Path, &[u8]) -> Result<()>,
        change: impl FnOnce(&mut Self),
    ) -> Result<Self> {
        let mut policy = Self::read(data_dir)?;
        change(&mut policy);
        policy.write_with(data_dir, write_file)?;
        Ok(policy)
    }

    /// Returns whether consent is recorded for `tier`.
    pub(crate) const fn allows_software(&self, tier: SoftwareFallbackTier) -> bool {
        self.software_consent.is_allowed(tier)
    }

    /// Grants consent for `tier` alone.
    pub(crate) fn grant_consent(&mut self, tier: SoftwareFallbackTier) {
        self.software_consent.grant(tier);
    }

    /// Revokes consent for `tier` alone.
    pub(crate) fn revoke_consent(&mut self, tier: SoftwareFallbackTier) {
        self.software_consent.revoke(tier);
    }

    /// Returns whether the voluntary upgrade notice for `(current_fingerprint, best_available)`
    /// has already been dismissed.
    ///
    /// Dismissing a weaker upgrade (such as hybrid) never suppresses a stronger
    /// newly available upgrade (such as hardware ML-DSA-65 or ML-DSA-87).
    pub(crate) fn is_upgrade_dismissed(
        &self,
        current_fingerprint: &Fingerprint,
        best_available: IdentityKind,
    ) -> bool {
        let fp_hex = current_fingerprint.to_hex();
        let target_rank = IdentityKindTag::from_kind(best_available).strength_rank();
        self.dismissed_upgrades.iter().any(|entry| {
            entry.fingerprint == fp_hex && entry.best_available.strength_rank() >= target_rank
        })
    }

    /// Records dismissal of the upgrade notice for `(current_fingerprint, best_available)`.
    pub(crate) fn dismiss_upgrade(
        &mut self,
        current_fingerprint: &Fingerprint,
        best_available: IdentityKind,
    ) {
        let fp_hex = current_fingerprint.to_hex();
        let tag = IdentityKindTag::from_kind(best_available);
        if !self
            .dismissed_upgrades
            .iter()
            .any(|entry| entry.fingerprint == fp_hex && entry.best_available == tag)
        {
            self.dismissed_upgrades.push(DismissedUpgradeNotice {
                fingerprint: fp_hex,
                best_available: tag,
            });
        }
    }

    /// Clears upgrade dismissals on identity replacement or reset while
    /// preserving per-tier software consent.
    pub(crate) fn clear_dismissed_upgrades(&mut self) {
        self.dismissed_upgrades.clear();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A data directory with no policy has the default one: no software
    /// allowed, nothing dismissed.
    #[test]
    fn no_policy_allows_no_software() {
        let directory = tempfile::tempdir().unwrap();
        let policy = IdentityPolicy::read(directory.path()).unwrap();
        assert_eq!(policy.allow_software, None);
        assert_eq!(policy.dismissed_software_notice_fingerprint, None);
    }

    /// A policy is kept owner-only, as written, and reads back as it was.
    #[test]
    fn a_policy_reads_back_as_it_was_written() {
        let directory = tempfile::tempdir().unwrap();
        let policy = IdentityPolicy {
            allow_software: Some(SoftwareFallbackTier::System),
            dismissed_software_notice_fingerprint: Some("sha256:abc".to_owned()),
            ..IdentityPolicy::default()
        };
        policy.write(directory.path()).unwrap();
        let path = directory.path().join("server-identity-policy.json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            json!({
                "allow_software": "system",
                "dismissed_software_notice_fingerprint": "sha256:abc",
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(IdentityPolicy::read(directory.path()).unwrap(), policy);
    }

    /// A policy missing a field takes its default, and one with a field a
    /// later Shaman added keeps it, written back as it was.
    #[test]
    fn a_policy_defaults_what_it_lacks_and_keeps_what_it_does_not_know() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server-identity-policy.json");
        fs::write(&path, r#"{ "allow_software": "file", "later": [1, 2] }"#).unwrap();

        let mut policy = IdentityPolicy::read(directory.path()).unwrap();
        assert_eq!(policy.allow_software, Some(SoftwareFallbackTier::File));
        assert_eq!(policy.dismissed_software_notice_fingerprint, None);

        policy.allow_software = None;
        policy.write(directory.path()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            json!({
                "allow_software": null,
                "dismissed_software_notice_fingerprint": null,
                "later": [1, 2],
            })
        );

        fs::write(&path, "{}").unwrap();
        assert_eq!(
            IdentityPolicy::read(directory.path()).unwrap(),
            IdentityPolicy::default()
        );
    }

    /// A policy that cannot be read fails, and is never taken for the
    /// default, which would allow less than its user said.
    #[test]
    fn an_unreadable_policy_fails() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("server-identity-policy.json"),
            r#"{ "allow_software": "floppy" }"#,
        )
        .unwrap();
        let error = IdentityPolicy::read(directory.path()).unwrap_err();
        assert!(
            format!("{error:#}").starts_with("read server identity policy"),
            "{error:#}"
        );
    }

    #[test]
    fn pq_policy_per_tier_consent_is_independent_and_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = PqIdentityPolicy::read(dir.path()).unwrap();
        assert!(!policy.allows_software(SoftwareFallbackTier::System));
        assert!(!policy.allows_software(SoftwareFallbackTier::File));

        policy.grant_consent(SoftwareFallbackTier::System);
        assert!(policy.allows_software(SoftwareFallbackTier::System));
        assert!(
            !policy.allows_software(SoftwareFallbackTier::File),
            "system consent must never cascade to file"
        );

        policy.grant_consent(SoftwareFallbackTier::File);
        assert!(policy.allows_software(SoftwareFallbackTier::System));
        assert!(policy.allows_software(SoftwareFallbackTier::File));

        policy.write(dir.path()).unwrap();
        let path = PqIdentityPolicy::path(dir.path());
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let mut loaded = PqIdentityPolicy::read(dir.path()).unwrap();
        assert_eq!(loaded, policy);

        loaded.revoke_consent(SoftwareFallbackTier::System);
        assert!(!loaded.allows_software(SoftwareFallbackTier::System));
        assert!(
            loaded.allows_software(SoftwareFallbackTier::File),
            "revoking system consent must leave file consent intact"
        );

        loaded.revoke_consent(SoftwareFallbackTier::File);
        assert!(!loaded.allows_software(SoftwareFallbackTier::File));
    }

    #[test]
    fn pq_policy_ignores_and_strips_pre_break_legacy_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = PqIdentityPolicy::path(dir.path());
        fs::write(
            &path,
            r#"{ "allow_software": "file", "dismissed_software_notice_fingerprint": "sha256:old", "future_field": 42 }"#,
        )
        .unwrap();

        let mut policy = PqIdentityPolicy::read(dir.path()).unwrap();
        assert!(!policy.allows_software(SoftwareFallbackTier::System));
        assert!(!policy.allows_software(SoftwareFallbackTier::File));
        assert!(!policy.later.contains_key("allow_software"));
        assert!(
            !policy
                .later
                .contains_key("dismissed_software_notice_fingerprint")
        );
        assert_eq!(policy.later.get("future_field"), Some(&json!(42)));

        // Re-inserting legacy keys manually into `later` must still be stripped on write.
        policy
            .later
            .insert("allow_software".to_owned(), json!("file"));
        policy.grant_consent(SoftwareFallbackTier::System);
        policy.write(dir.path()).unwrap();

        let written: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let obj = written.as_object().unwrap();
        assert!(!obj.contains_key("allow_software"));
        assert!(!obj.contains_key("dismissed_software_notice_fingerprint"));
        assert_eq!(obj.get("future_field"), Some(&json!(42)));
    }

    #[test]
    fn pq_policy_upgrade_dismissal_is_per_fingerprint_and_strongest_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let fp_a = Fingerprint::from_bytes([0x11; 32]);
        let fp_b = Fingerprint::from_bytes([0x22; 32]);

        let mut policy = PqIdentityPolicy::default();
        policy.grant_consent(SoftwareFallbackTier::System);
        policy.dismiss_upgrade(&fp_a, IdentityKind::HybridMlDsa65EcdsaP256Sha512);
        policy.write(dir.path()).unwrap();

        let mut loaded = PqIdentityPolicy::read(dir.path()).unwrap();
        assert!(loaded.is_upgrade_dismissed(&fp_a, IdentityKind::HybridMlDsa65EcdsaP256Sha512));
        assert!(
            !loaded.is_upgrade_dismissed(&fp_a, IdentityKind::HardwareMlDsa65),
            "dismissing hybrid must still allow a later hardware ML-DSA-65 offer"
        );
        assert!(
            !loaded.is_upgrade_dismissed(&fp_a, IdentityKind::HardwareMlDsa87),
            "dismissing hybrid must still allow a later hardware ML-DSA-87 offer"
        );
        assert!(
            !loaded.is_upgrade_dismissed(&fp_b, IdentityKind::HybridMlDsa65EcdsaP256Sha512),
            "dismissing for one fingerprint must not suppress another"
        );

        loaded.clear_dismissed_upgrades();
        assert!(!loaded.is_upgrade_dismissed(&fp_a, IdentityKind::HybridMlDsa65EcdsaP256Sha512));
        assert!(
            loaded.allows_software(SoftwareFallbackTier::System),
            "clearing dismissals on reset/replacement must preserve per-tier software consent"
        );
    }

    #[test]
    fn pq_policy_fails_closed_on_invalid_dismissed_fingerprint_and_preserves_later_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = PqIdentityPolicy::path(dir.path());
        fs::write(
            &path,
            r#"{ "dismissed_upgrades": [{ "fingerprint": "not-64-hex", "best_available": "hardware_ml_dsa_87" }] }"#,
        )
        .unwrap();
        assert!(PqIdentityPolicy::read(dir.path()).is_err());

        fs::write(
            &path,
            r#"{ "software_consent": { "system": true }, "future_flag": "kept" }"#,
        )
        .unwrap();
        let policy = PqIdentityPolicy::read(dir.path()).unwrap();
        assert!(policy.allows_software(SoftwareFallbackTier::System));
        assert!(!policy.allows_software(SoftwareFallbackTier::File));
        assert_eq!(policy.later.get("future_flag"), Some(&json!("kept")));
    }
}
