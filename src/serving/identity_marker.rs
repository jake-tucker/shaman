//! Strict tagged `server-identity.json` marker covering every post-quantum
//! identity component and platform storage reference, plus the Shaman Apple
//! Secure Enclave blob envelope guard (ADR-0115, ADR-0116, Spec #1130).
//!
//! Staged behind internal interfaces until cutover (#1146).

#![cfg_attr(not(test), allow(dead_code))]

use std::{
    fmt, fs, io,
    path::{Component, Path},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use shaman_identity::{FORMAT_V1, Fingerprint, IdentityAlgorithm, IdentityKind, IdentityStrategy};
use subtle::ConstantTimeEq;

use super::{
    hardware::{LinuxTpmParentSrk, base64_bytes},
    identity_policy::SoftwareFallbackTier,
};
use crate::{runtime::protect_current_user_file, secret_store::ItemId};

/// User-facing message required when a saved or presented identity uses a
/// format, strategy, or algorithm this build does not recognise (Spec #1130, #1123).
pub(crate) const UNKNOWN_IDENTITY_MESSAGE: &str =
    "Update Shaman on this machine to recognise this identity.";

/// Persisted strategy tag in `server-identity.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MarkerStrategy {
    Hardware,
    Hybrid,
    Software,
}

impl From<IdentityStrategy> for MarkerStrategy {
    fn from(strategy: IdentityStrategy) -> Self {
        match strategy {
            IdentityStrategy::Hardware => Self::Hardware,
            IdentityStrategy::Hybrid => Self::Hybrid,
            IdentityStrategy::Software => Self::Software,
        }
    }
}

impl From<MarkerStrategy> for IdentityStrategy {
    fn from(strategy: MarkerStrategy) -> Self {
        match strategy {
            MarkerStrategy::Hardware => Self::Hardware,
            MarkerStrategy::Hybrid => Self::Hybrid,
            MarkerStrategy::Software => Self::Software,
        }
    }
}

/// Persisted algorithm tag in `server-identity.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub(crate) enum MarkerAlgorithm {
    #[serde(rename = "ml_dsa_87")]
    MlDsa87,
    #[serde(rename = "ml_dsa_65")]
    MlDsa65,
    #[serde(rename = "id_mldsa65_ecdsa_p256_sha512")]
    MlDsa65EcdsaP256Sha512,
}

impl From<IdentityAlgorithm> for MarkerAlgorithm {
    fn from(algorithm: IdentityAlgorithm) -> Self {
        match algorithm {
            IdentityAlgorithm::MlDsa87 => Self::MlDsa87,
            IdentityAlgorithm::MlDsa65 => Self::MlDsa65,
            IdentityAlgorithm::MlDsa65EcdsaP256Sha512 => Self::MlDsa65EcdsaP256Sha512,
        }
    }
}

impl From<MarkerAlgorithm> for IdentityAlgorithm {
    fn from(algorithm: MarkerAlgorithm) -> Self {
        match algorithm {
            MarkerAlgorithm::MlDsa87 => Self::MlDsa87,
            MarkerAlgorithm::MlDsa65 => Self::MlDsa65,
            MarkerAlgorithm::MlDsa65EcdsaP256Sha512 => Self::MlDsa65EcdsaP256Sha512,
        }
    }
}

/// Windows current-user software ML-DSA storage reference (Spec #1130, #1135).
///
/// Prefers a non-exportable current-user key in the Microsoft Software Key
/// Storage Provider (`software_ksp`) and uses a DPAPI-protected seed
/// (`dpapi_seed`) otherwise. Never uses a plaintext file for a hybrid half.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "store", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum WindowsSoftwareRef {
    /// Current-user non-exportable key in the Microsoft Software KSP.
    SoftwareKsp { item: ItemId },
    /// Current-user DPAPI-protected FIPS 204 seed stored inline in the marker.
    DpapiSeed {
        #[serde(with = "base64_bytes")]
        protected_seed: Vec<u8>,
    },
}

/// Tagged storage reference covering every component of a post-quantum identity
/// across macOS, Windows, and Linux (Spec #1130, #1118).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum StorageReference {
    /// Hardware ML-DSA-87 or ML-DSA-65 kept in the Apple Secure Enclave,
    /// wrapped in a [`AppleKeyEnvelope`] stored in the login keychain under `item`.
    MacosSecureEnclave {
        item: ItemId,
        envelope_checksum: String,
    },
    /// macOS hybrid: Secure Enclave P-256 (`p256_enclave_item`, wrapped in an
    /// [`AppleKeyEnvelope`]) + ML-DSA-65 seed in the login keychain (`ml_dsa_65_keychain_item`).
    MacosHybrid {
        p256_enclave_item: ItemId,
        p256_envelope_checksum: String,
        ml_dsa_65_keychain_item: ItemId,
    },
    /// Windows hybrid: current-user TPM P-256 via CNG (`p256_tpm_item`) +
    /// ML-DSA-65 in Microsoft Software KSP or DPAPI-protected seed (`ml_dsa_65`).
    WindowsHybrid {
        p256_tpm_item: ItemId,
        ml_dsa_65: WindowsSoftwareRef,
    },
    /// Linux hybrid: TPM P-256 signing key + ML-DSA-65 seed sealed under the
    /// exact same TPM storage parent (`parent_srk`), all wrapped blobs inline.
    LinuxHybrid {
        parent_srk: LinuxTpmParentSrk,
        #[serde(with = "base64_bytes")]
        p256_private_blob: Vec<u8>,
        #[serde(with = "base64_bytes")]
        p256_public_blob: Vec<u8>,
        #[serde(with = "base64_bytes")]
        ml_dsa_65_sealed_private_blob: Vec<u8>,
        #[serde(with = "base64_bytes")]
        ml_dsa_65_sealed_public_blob: Vec<u8>,
    },
    /// Software-only ML-DSA-87 seed in the macOS login keychain.
    MacosKeychain { item: ItemId },
    /// Software-only ML-DSA-87 non-exportable key in the Windows Microsoft Software KSP.
    WindowsSoftwareKsp { item: ItemId },
    /// Software-only ML-DSA-87 DPAPI-protected seed on Windows.
    WindowsDpapiSeed {
        #[serde(with = "base64_bytes")]
        protected_seed: Vec<u8>,
    },
    /// Software-only ML-DSA-87 seed in the Linux Secret Service keyring.
    LinuxSecretService { item: ItemId },
    /// Software-only ML-DSA-87 seed in an owner-only file in `data_dir`.
    /// Never permitted for a hardware or hybrid identity.
    SoftwareFile { file_name: String },
}

impl StorageReference {
    /// Returns whether this storage reference is compatible with `kind`.
    pub(crate) fn matches_kind(&self, kind: IdentityKind) -> bool {
        matches!(
            (kind, self),
            (
                IdentityKind::HardwareMlDsa87 | IdentityKind::HardwareMlDsa65,
                Self::MacosSecureEnclave { .. },
            ) | (
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                Self::MacosHybrid { .. } | Self::WindowsHybrid { .. } | Self::LinuxHybrid { .. },
            ) | (
                IdentityKind::SoftwareMlDsa87,
                Self::MacosKeychain { .. }
                    | Self::WindowsSoftwareKsp { .. }
                    | Self::WindowsDpapiSeed { .. }
                    | Self::LinuxSecretService { .. }
                    | Self::SoftwareFile { .. },
            )
        )
    }

    /// Returns whether this storage reference belongs to the platform this
    /// binary runs on (cross-platform data directory copies fail closed as
    /// confirmed permanent loss).
    pub(crate) const fn is_native_platform(&self) -> bool {
        match self {
            Self::MacosSecureEnclave { .. }
            | Self::MacosHybrid { .. }
            | Self::MacosKeychain { .. } => cfg!(target_os = "macos"),
            Self::WindowsHybrid { .. }
            | Self::WindowsSoftwareKsp { .. }
            | Self::WindowsDpapiSeed { .. } => cfg!(windows),
            Self::LinuxHybrid { .. } | Self::LinuxSecretService { .. } => cfg!(target_os = "linux"),
            Self::SoftwareFile { .. } => true,
        }
    }

    /// Software-only storage tier, or `None` for hardware and hybrid identities.
    pub(crate) const fn software_tier(&self) -> Option<SoftwareFallbackTier> {
        match self {
            Self::MacosSecureEnclave { .. }
            | Self::MacosHybrid { .. }
            | Self::WindowsHybrid { .. }
            | Self::LinuxHybrid { .. } => None,
            Self::MacosKeychain { .. }
            | Self::WindowsSoftwareKsp { .. }
            | Self::WindowsDpapiSeed { .. }
            | Self::LinuxSecretService { .. } => Some(SoftwareFallbackTier::System),
            Self::SoftwareFile { .. } => Some(SoftwareFallbackTier::File),
        }
    }

    /// Relative seed file name inside `data_dir` if kept in an owner-only file.
    pub(crate) fn file_name(&self) -> Option<&str> {
        match self {
            Self::SoftwareFile { file_name } => Some(file_name.as_str()),
            _ => None,
        }
    }

    /// Bare human-readable storage noun phrase without leading prepositions or
    /// trailing qualifiers, suitable for interpolation in sentences such as
    /// `"Keys kept in {storage_name} alone..."` or
    /// `"identity marker expects {storage_name} from another platform"`.
    pub(crate) const fn storage_name(&self) -> &'static str {
        match self {
            Self::MacosSecureEnclave { .. } => "the Secure Enclave",
            Self::MacosHybrid { .. } => "the Secure Enclave and login keychain",
            Self::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { .. },
                ..
            } => "the TPM and Windows Software Key Storage Provider",
            Self::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::DpapiSeed { .. },
                ..
            } => "the TPM and Windows DPAPI storage",
            Self::LinuxHybrid { .. } => "the TPM and TPM-sealed storage",
            Self::MacosKeychain { .. } => "the login keychain",
            Self::WindowsSoftwareKsp { .. } => "the Windows Software Key Storage Provider",
            Self::WindowsDpapiSeed { .. } => "Windows DPAPI storage",
            Self::LinuxSecretService { .. } => "the Secret Service keyring",
            Self::SoftwareFile { .. } => "an owner-only file in the data directory",
        }
    }

    /// Human-readable storage description leading local status lines (Spec #1130, #1123).
    pub(crate) const fn display_location(&self) -> &'static str {
        match self {
            Self::MacosSecureEnclave { .. } => "In the Secure Enclave",
            Self::MacosHybrid { .. } => "Split between the Secure Enclave and login keychain",
            Self::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { .. },
                ..
            } => "Split between the TPM and Windows Software Key Storage Provider",
            Self::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::DpapiSeed { .. },
                ..
            } => "Split between the TPM and Windows DPAPI storage",
            Self::LinuxHybrid { .. } => "Split between the TPM and TPM-sealed storage",
            Self::MacosKeychain { .. } => "In the login keychain alone",
            Self::WindowsSoftwareKsp { .. } => "In the Windows Software Key Storage Provider alone",
            Self::WindowsDpapiSeed { .. } => "In Windows DPAPI storage alone",
            Self::LinuxSecretService { .. } => "In the Secret Service keyring alone",
            Self::SoftwareFile { .. } => "In an owner-only file alone",
        }
    }
}

/// Strict tagged `server-identity.json` record covering every component of a
/// post-quantum identity (Spec #1130, ADR-0116).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IdentityMarker {
    /// Canonical identity format byte (`FORMAT_V1` = `1`).
    pub(crate) format: u8,
    /// Declared strategy (`hardware`, `hybrid`, `software`).
    pub(crate) strategy: MarkerStrategy,
    /// Canonical algorithm (`ml_dsa_87`, `ml_dsa_65`, `id_mldsa65_ecdsa_p256_sha512`).
    pub(crate) algorithm: MarkerAlgorithm,
    /// Full 64-character lowercase hex BLAKE3-256 fingerprint of the canonical identity.
    pub(crate) fingerprint: String,
    /// Storage references for every component of this identity.
    pub(crate) storage: StorageReference,
}

/// Validated view of an [`IdentityMarker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedMarker {
    pub(crate) marker: IdentityMarker,
    pub(crate) kind: IdentityKind,
    pub(crate) fingerprint: Fingerprint,
}

impl ValidatedMarker {
    /// Formats the persistent local identity summary line (actual storage first,
    /// then algorithm in parentheses — Spec #1130, #1123).
    pub(crate) fn display_summary(&self) -> String {
        let alg = match self.kind {
            IdentityKind::HardwareMlDsa87 | IdentityKind::SoftwareMlDsa87 => "ML-DSA-87",
            IdentityKind::HardwareMlDsa65 => "ML-DSA-65",
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => "P-256 with ML-DSA-65",
        };
        format!("{} ({alg})", self.marker.storage.display_location())
    }
}

/// Why reading or validating `server-identity.json` failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MarkerReadError {
    /// The marker uses an unknown format version, strategy, algorithm, or
    /// combination written by a newer Shaman; preserve saved state.
    Unsupported { detail: String },
    /// The marker file is corrupt, truncated, has unknown fields, invalid hex,
    /// or inconsistent storage/strategy metadata.
    Corrupt { detail: String },
    /// Underlying filesystem read or permission error.
    Io { detail: String },
}

impl MarkerReadError {
    pub(crate) fn user_message(&self) -> String {
        match self {
            Self::Unsupported { .. } => UNKNOWN_IDENTITY_MESSAGE.to_owned(),
            Self::Corrupt { detail } => format!("saved identity record is unreadable: {detail}"),
            Self::Io { detail } => format!("could not read saved identity record: {detail}"),
        }
    }
}

impl fmt::Display for MarkerReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.user_message())
    }
}

impl std::error::Error for MarkerReadError {}

impl IdentityMarker {
    /// Constructs a new [`IdentityMarker`] from validated components.
    pub(crate) fn new(
        kind: IdentityKind,
        fingerprint: Fingerprint,
        storage: StorageReference,
    ) -> Result<Self, MarkerReadError> {
        let marker = Self {
            format: FORMAT_V1,
            strategy: kind.strategy().into(),
            algorithm: kind.algorithm().into(),
            fingerprint: fingerprint.to_hex(),
            storage,
        };
        marker.validate()?;
        Ok(marker)
    }

    /// Encodes this marker as canonical pretty JSON with trailing newline.
    pub(crate) fn to_json_bytes(&self) -> Result<Vec<u8>> {
        let mut encoded =
            serde_json::to_vec_pretty(self).context("encode server identity marker")?;
        encoded.push(b'\n');
        Ok(encoded)
    }

    /// Reads and validates `server-identity.json` at `path`.
    ///
    /// Returns `Ok(None)` ONLY when the file does not exist (`NotFound`).
    /// Never mistakes an unreadable, corrupt, or unsupported marker for absent.
    pub(crate) fn read_file(path: &Path) -> Result<Option<ValidatedMarker>, MarkerReadError> {
        match fs::read(path) {
            Ok(bytes) => {
                protect_current_user_file(path).map_err(|err| MarkerReadError::Io {
                    detail: format!("{err:#}"),
                })?;
                Self::from_json_bytes(&bytes).map(Some)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(MarkerReadError::Io {
                detail: error.to_string(),
            }),
        }
    }

    /// Decodes and validates marker JSON bytes, cleanly separating unsupported
    /// future format/strategy/algorithm values from damaged/corrupt data.
    pub(crate) fn from_json_bytes(bytes: &[u8]) -> Result<ValidatedMarker, MarkerReadError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|err| MarkerReadError::Corrupt {
                detail: format!("invalid JSON: {err}"),
            })?;
        let obj = value.as_object().ok_or_else(|| MarkerReadError::Corrupt {
            detail: "marker must be a JSON object".to_owned(),
        })?;

        // Check format, strategy, and algorithm before strict deserialization so
        // newer/unknown values classify as Unsupported rather than Corrupt.
        let format = obj
            .get("format")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| MarkerReadError::Corrupt {
                detail: "missing or non-integer `format` field".to_owned(),
            })?;
        if format != u64::from(FORMAT_V1) {
            return Err(MarkerReadError::Unsupported {
                detail: format!("unsupported marker format {format}"),
            });
        }

        let strategy_str = obj
            .get("strategy")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| MarkerReadError::Corrupt {
                detail: "missing or non-string `strategy` field".to_owned(),
            })?;
        let strategy = match strategy_str {
            "hardware" => IdentityStrategy::Hardware,
            "hybrid" => IdentityStrategy::Hybrid,
            "software" => IdentityStrategy::Software,
            other => {
                return Err(MarkerReadError::Unsupported {
                    detail: format!("unsupported marker strategy {other:?}"),
                });
            }
        };

        let algorithm_str = obj
            .get("algorithm")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| MarkerReadError::Corrupt {
                detail: "missing or non-string `algorithm` field".to_owned(),
            })?;
        let algorithm = match algorithm_str {
            "ml_dsa_87" => IdentityAlgorithm::MlDsa87,
            "ml_dsa_65" => IdentityAlgorithm::MlDsa65,
            "id_mldsa65_ecdsa_p256_sha512" => IdentityAlgorithm::MlDsa65EcdsaP256Sha512,
            other => {
                return Err(MarkerReadError::Unsupported {
                    detail: format!("unsupported marker algorithm {other:?}"),
                });
            }
        };

        if IdentityKind::from_parts(strategy, algorithm).is_none() {
            return Err(MarkerReadError::Unsupported {
                detail: format!(
                    "unsupported strategy/algorithm combination ({strategy}, {algorithm})"
                ),
            });
        }

        // Check `storage.kind` (and nested Windows hybrid store tag) before strict
        // deserialization so a newer storage backend (such as future native TPM ML-DSA)
        // classifies as Unsupported rather than Corrupt.
        if let Some(storage_obj) = obj.get("storage").and_then(serde_json::Value::as_object)
            && let Some(kind_str) = storage_obj.get("kind").and_then(serde_json::Value::as_str)
        {
            match kind_str {
                "macos_secure_enclave"
                | "macos_hybrid"
                | "linux_hybrid"
                | "macos_keychain"
                | "windows_software_ksp"
                | "windows_dpapi_seed"
                | "linux_secret_service"
                | "software_file" => {}
                "windows_hybrid" => {
                    if let Some(store_str) = storage_obj
                        .get("ml_dsa_65")
                        .and_then(serde_json::Value::as_object)
                        .and_then(|sw| sw.get("store"))
                        .and_then(serde_json::Value::as_str)
                        && !matches!(store_str, "software_ksp" | "dpapi_seed")
                    {
                        return Err(MarkerReadError::Unsupported {
                            detail: format!(
                                "unsupported Windows hybrid software store {store_str:?}"
                            ),
                        });
                    }
                }
                other => {
                    return Err(MarkerReadError::Unsupported {
                        detail: format!("unsupported marker storage kind {other:?}"),
                    });
                }
            }
        }

        let marker: Self =
            serde_json::from_value(value).map_err(|err| MarkerReadError::Corrupt {
                detail: err.to_string(),
            })?;
        marker.validate()
    }

    /// Validates all internal invariants of this marker.
    pub(crate) fn validate(&self) -> Result<ValidatedMarker, MarkerReadError> {
        if self.format != FORMAT_V1 {
            return Err(MarkerReadError::Unsupported {
                detail: format!("unsupported marker format {}", self.format),
            });
        }
        let strategy: IdentityStrategy = self.strategy.into();
        let algorithm: IdentityAlgorithm = self.algorithm.into();
        let Some(kind) = IdentityKind::from_parts(strategy, algorithm) else {
            return Err(MarkerReadError::Unsupported {
                detail: format!(
                    "unsupported strategy/algorithm combination ({strategy}, {algorithm})"
                ),
            });
        };
        let fingerprint =
            Fingerprint::from_hex(&self.fingerprint).map_err(|err| MarkerReadError::Corrupt {
                detail: format!("invalid fingerprint: {err}"),
            })?;

        if !self.storage.matches_kind(kind) {
            return Err(MarkerReadError::Corrupt {
                detail: format!(
                    "storage reference does not match declared identity ({strategy}, {algorithm})"
                ),
            });
        }

        match &self.storage {
            StorageReference::MacosSecureEnclave {
                envelope_checksum, ..
            } => {
                validate_checksum_hex(envelope_checksum)?;
            }
            StorageReference::MacosHybrid {
                p256_envelope_checksum,
                ..
            } => {
                validate_checksum_hex(p256_envelope_checksum)?;
            }
            StorageReference::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::DpapiSeed { protected_seed },
                ..
            }
            | StorageReference::WindowsDpapiSeed { protected_seed } => {
                if protected_seed.is_empty() {
                    return Err(MarkerReadError::Corrupt {
                        detail: "empty DPAPI protected seed blob".to_owned(),
                    });
                }
            }
            StorageReference::LinuxHybrid {
                p256_private_blob,
                p256_public_blob,
                ml_dsa_65_sealed_private_blob,
                ml_dsa_65_sealed_public_blob,
                ..
            } => {
                if p256_private_blob.is_empty()
                    || p256_public_blob.is_empty()
                    || ml_dsa_65_sealed_private_blob.is_empty()
                    || ml_dsa_65_sealed_public_blob.is_empty()
                {
                    return Err(MarkerReadError::Corrupt {
                        detail: "Linux hybrid marker has an empty TPM blob".to_owned(),
                    });
                }
            }
            StorageReference::SoftwareFile { file_name } => {
                validate_seed_file_name(file_name)?;
            }
            StorageReference::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { .. },
                ..
            }
            | StorageReference::MacosKeychain { .. }
            | StorageReference::WindowsSoftwareKsp { .. }
            | StorageReference::LinuxSecretService { .. } => {}
        }

        Ok(ValidatedMarker {
            marker: self.clone(),
            kind,
            fingerprint,
        })
    }
}

fn validate_checksum_hex(hex: &str) -> Result<(), MarkerReadError> {
    Fingerprint::from_hex(hex)
        .map(|_| ())
        .map_err(|_| MarkerReadError::Corrupt {
            detail: "Apple envelope checksum must be 64 lowercase hex characters".to_owned(),
        })
}

fn validate_seed_file_name(file_name: &str) -> Result<(), MarkerReadError> {
    if file_name.is_empty() {
        return Err(MarkerReadError::Corrupt {
            detail: "software seed file_name must not be empty".to_owned(),
        });
    }
    let mut components = Path::new(file_name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) if !file_name.contains(['/', '\\']) => Ok(()),
        _ => Err(MarkerReadError::Corrupt {
            detail: format!("software seed file_name {file_name:?} must be a single file name"),
        }),
    }
}

// ---------------------------------------------------------------------------
// Apple Secure Enclave envelope guard (Spec #1130, #1118, #1134)
// ---------------------------------------------------------------------------

/// Magic header prefix for Shaman's Apple Secure Enclave key envelope.
pub(crate) const APPLE_ENVELOPE_MAGIC: &[u8; 4] = b"SHMN";
/// Current Apple key envelope format version byte.
pub(crate) const APPLE_ENVELOPE_FORMAT_V1: u8 = 0x01;
/// Header length: magic (4) + format (1) + algorithm (1) + reserved (2) + blob_len (4).
const APPLE_ENVELOPE_HEADER_LEN: usize = 12;
/// BLAKE3 checksum length appended after the raw blob.
const APPLE_ENVELOPE_CHECKSUM_LEN: usize = 32;

/// Algorithm tag carried inside a Shaman [`AppleKeyEnvelope`].
///
/// Checked against the identity record BEFORE selecting a CryptoKit initializer
/// so a wrong-algorithm Secure Enclave blob can never abort the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum AppleEnvelopeAlgorithm {
    MlDsa87 = 0x01,
    MlDsa65 = 0x02,
    P256 = 0x03,
}

impl AppleEnvelopeAlgorithm {
    pub(crate) const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::MlDsa87),
            0x02 => Some(Self::MlDsa65),
            0x03 => Some(Self::P256),
            _ => None,
        }
    }

    /// Returns the expected Apple envelope algorithm for a validated marker.
    pub(crate) const fn expected_for_marker(
        kind: IdentityKind,
        storage: &StorageReference,
    ) -> Option<Self> {
        match (kind, storage) {
            (IdentityKind::HardwareMlDsa87, StorageReference::MacosSecureEnclave { .. }) => {
                Some(Self::MlDsa87)
            }
            (IdentityKind::HardwareMlDsa65, StorageReference::MacosSecureEnclave { .. }) => {
                Some(Self::MlDsa65)
            }
            (IdentityKind::HybridMlDsa65EcdsaP256Sha512, StorageReference::MacosHybrid { .. }) => {
                Some(Self::P256)
            }
            _ => None,
        }
    }
}

/// Why decoding or validating an [`AppleKeyEnvelope`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AppleEnvelopeError {
    EmptyBlob,
    Truncated,
    TrailingBytes,
    InvalidMagic,
    UnsupportedFormat(u8),
    InvalidReservedBytes,
    UnknownAlgorithmTag(u8),
    ChecksumMismatch,
    MarkerChecksumMismatch,
    AlgorithmMismatch {
        expected: AppleEnvelopeAlgorithm,
        actual: AppleEnvelopeAlgorithm,
    },
}

impl fmt::Display for AppleEnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBlob => f.write_str("Apple key envelope blob must not be empty"),
            Self::Truncated => f.write_str("Apple key envelope is truncated"),
            Self::TrailingBytes => f.write_str("Apple key envelope has trailing bytes"),
            Self::InvalidMagic => f.write_str("Apple key envelope magic header is invalid"),
            Self::UnsupportedFormat(v) => {
                write!(f, "unsupported Apple key envelope format version 0x{v:02x}")
            }
            Self::InvalidReservedBytes => {
                f.write_str("Apple key envelope reserved header bytes must be zero")
            }
            Self::UnknownAlgorithmTag(tag) => {
                write!(f, "unknown Apple key envelope algorithm tag 0x{tag:02x}")
            }
            Self::ChecksumMismatch => {
                f.write_str("Apple key envelope checksum does not match header and blob")
            }
            Self::MarkerChecksumMismatch => {
                f.write_str("Apple key envelope checksum does not match server-identity.json")
            }
            Self::AlgorithmMismatch { expected, actual } => write!(
                f,
                "Apple key envelope algorithm mismatch: expected {expected:?}, got {actual:?}"
            ),
        }
    }
}

impl std::error::Error for AppleEnvelopeError {}

/// Shaman envelope wrapping an opaque Apple Secure Enclave `dataRepresentation`
/// blob with explicit format, algorithm tag, and BLAKE3 accident-detection
/// checksum over header and blob (Spec #1130, #1118).
pub(crate) struct AppleKeyEnvelope;

impl AppleKeyEnvelope {
    /// Encodes `blob` with `algorithm` into a Shaman envelope and returns
    /// `(envelope_bytes, checksum_hex)`.
    pub(crate) fn encode(
        algorithm: AppleEnvelopeAlgorithm,
        blob: &[u8],
    ) -> Result<(Vec<u8>, String), AppleEnvelopeError> {
        if blob.is_empty() {
            return Err(AppleEnvelopeError::EmptyBlob);
        }
        let blob_len = u32::try_from(blob.len()).map_err(|_| AppleEnvelopeError::TrailingBytes)?;
        let mut out = Vec::with_capacity(
            APPLE_ENVELOPE_HEADER_LEN + blob.len() + APPLE_ENVELOPE_CHECKSUM_LEN,
        );
        out.extend_from_slice(APPLE_ENVELOPE_MAGIC);
        out.push(APPLE_ENVELOPE_FORMAT_V1);
        out.push(algorithm as u8);
        out.extend_from_slice(&[0x00, 0x00]);
        out.extend_from_slice(&blob_len.to_be_bytes());
        out.extend_from_slice(blob);

        let checksum = blake3::hash(&out);
        let checksum_bytes = *checksum.as_bytes();
        out.extend_from_slice(&checksum_bytes);
        let checksum_hex = Fingerprint::from_bytes(checksum_bytes).to_hex();
        Ok((out, checksum_hex))
    }

    /// Validates magic, format, length, BLAKE3 checksum of header+blob,
    /// marker-recorded checksum, and expected algorithm BEFORE returning the
    /// raw CryptoKit blob. Never guesses by length.
    pub(crate) fn decode_and_verify(
        bytes: &[u8],
        expected_algorithm: AppleEnvelopeAlgorithm,
        expected_checksum_hex: &str,
    ) -> Result<Vec<u8>, AppleEnvelopeError> {
        if bytes.len() < APPLE_ENVELOPE_HEADER_LEN + APPLE_ENVELOPE_CHECKSUM_LEN {
            return Err(AppleEnvelopeError::Truncated);
        }
        if &bytes[..4] != APPLE_ENVELOPE_MAGIC {
            return Err(AppleEnvelopeError::InvalidMagic);
        }
        let format = bytes[4];
        if format != APPLE_ENVELOPE_FORMAT_V1 {
            return Err(AppleEnvelopeError::UnsupportedFormat(format));
        }
        let alg_byte = bytes[5];
        let actual_algorithm = AppleEnvelopeAlgorithm::from_byte(alg_byte)
            .ok_or(AppleEnvelopeError::UnknownAlgorithmTag(alg_byte))?;
        if bytes[6] != 0 || bytes[7] != 0 {
            return Err(AppleEnvelopeError::InvalidReservedBytes);
        }
        let blob_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if blob_len == 0 {
            return Err(AppleEnvelopeError::EmptyBlob);
        }
        let expected_total = APPLE_ENVELOPE_HEADER_LEN
            .checked_add(blob_len)
            .and_then(|n| n.checked_add(APPLE_ENVELOPE_CHECKSUM_LEN))
            .ok_or(AppleEnvelopeError::Truncated)?;
        if bytes.len() < expected_total {
            return Err(AppleEnvelopeError::Truncated);
        }
        if bytes.len() > expected_total {
            return Err(AppleEnvelopeError::TrailingBytes);
        }

        let (payload, checksum_slice) = bytes.split_at(APPLE_ENVELOPE_HEADER_LEN + blob_len);
        let computed = blake3::hash(payload);
        if !bool::from(computed.as_bytes().ct_eq(checksum_slice)) {
            return Err(AppleEnvelopeError::ChecksumMismatch);
        }

        let expected_checksum = Fingerprint::from_hex(expected_checksum_hex)
            .map_err(|_| AppleEnvelopeError::MarkerChecksumMismatch)?;
        if !bool::from(computed.as_bytes().ct_eq(expected_checksum.as_bytes())) {
            return Err(AppleEnvelopeError::MarkerChecksumMismatch);
        }

        if actual_algorithm != expected_algorithm {
            return Err(AppleEnvelopeError::AlgorithmMismatch {
                expected: expected_algorithm,
                actual: actual_algorithm,
            });
        }

        Ok(payload[APPLE_ENVELOPE_HEADER_LEN..].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fp(byte: u8) -> Fingerprint {
        Fingerprint::from_bytes([byte; 32])
    }

    fn sample_checksum(byte: u8) -> String {
        Fingerprint::from_bytes([byte; 32]).to_hex()
    }

    #[test]
    fn marker_round_trips_all_strategies_and_platforms_strictly() {
        let cases = vec![
            (
                IdentityKind::HardwareMlDsa87,
                StorageReference::MacosSecureEnclave {
                    item: ItemId::random(),
                    envelope_checksum: sample_checksum(0xaa),
                },
                "In the Secure Enclave (ML-DSA-87)",
            ),
            (
                IdentityKind::HardwareMlDsa65,
                StorageReference::MacosSecureEnclave {
                    item: ItemId::random(),
                    envelope_checksum: sample_checksum(0xbb),
                },
                "In the Secure Enclave (ML-DSA-65)",
            ),
            (
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                StorageReference::MacosHybrid {
                    p256_enclave_item: ItemId::random(),
                    p256_envelope_checksum: sample_checksum(0xcc),
                    ml_dsa_65_keychain_item: ItemId::random(),
                },
                "Split between the Secure Enclave and login keychain (P-256 with ML-DSA-65)",
            ),
            (
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                StorageReference::WindowsHybrid {
                    p256_tpm_item: ItemId::random(),
                    ml_dsa_65: WindowsSoftwareRef::SoftwareKsp {
                        item: ItemId::random(),
                    },
                },
                "Split between the TPM and Windows Software Key Storage Provider (P-256 with ML-DSA-65)",
            ),
            (
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                StorageReference::WindowsHybrid {
                    p256_tpm_item: ItemId::random(),
                    ml_dsa_65: WindowsSoftwareRef::DpapiSeed {
                        protected_seed: vec![1, 2, 3, 4],
                    },
                },
                "Split between the TPM and Windows DPAPI storage (P-256 with ML-DSA-65)",
            ),
            (
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                StorageReference::LinuxHybrid {
                    parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                    p256_private_blob: vec![10, 20],
                    p256_public_blob: vec![30, 40],
                    ml_dsa_65_sealed_private_blob: vec![50, 60],
                    ml_dsa_65_sealed_public_blob: vec![70, 80],
                },
                "Split between the TPM and TPM-sealed storage (P-256 with ML-DSA-65)",
            ),
            (
                IdentityKind::SoftwareMlDsa87,
                StorageReference::MacosKeychain {
                    item: ItemId::random(),
                },
                "In the login keychain alone (ML-DSA-87)",
            ),
            (
                IdentityKind::SoftwareMlDsa87,
                StorageReference::WindowsSoftwareKsp {
                    item: ItemId::random(),
                },
                "In the Windows Software Key Storage Provider alone (ML-DSA-87)",
            ),
            (
                IdentityKind::SoftwareMlDsa87,
                StorageReference::LinuxSecretService {
                    item: ItemId::random(),
                },
                "In the Secret Service keyring alone (ML-DSA-87)",
            ),
            (
                IdentityKind::SoftwareMlDsa87,
                StorageReference::SoftwareFile {
                    file_name: "server-identity-test.seed".to_owned(),
                },
                "In an owner-only file alone (ML-DSA-87)",
            ),
        ];

        for (kind, storage, expected_summary) in cases {
            let marker = IdentityMarker::new(kind, sample_fp(0x42), storage).unwrap();
            let json = marker.to_json_bytes().unwrap();
            let decoded = IdentityMarker::from_json_bytes(&json).unwrap();
            assert_eq!(decoded.marker, marker);
            assert_eq!(decoded.kind, kind);
            assert_eq!(decoded.fingerprint, sample_fp(0x42));
            assert_eq!(decoded.display_summary(), expected_summary);
        }
    }

    #[test]
    fn marker_forbids_hybrid_in_plaintext_file_and_unknown_fields() {
        let err = IdentityMarker::new(
            IdentityKind::HybridMlDsa65EcdsaP256Sha512,
            sample_fp(0x01),
            StorageReference::SoftwareFile {
                file_name: "bad.seed".to_owned(),
            },
        )
        .unwrap_err();
        assert!(matches!(err, MarkerReadError::Corrupt { .. }), "{err:?}");

        // Unknown fields fail closed as Corrupt.
        let mut marker_json: serde_json::Value = serde_json::from_slice(
            &IdentityMarker::new(
                IdentityKind::SoftwareMlDsa87,
                sample_fp(0x01),
                StorageReference::SoftwareFile {
                    file_name: "server-identity-1.seed".to_owned(),
                },
            )
            .unwrap()
            .to_json_bytes()
            .unwrap(),
        )
        .unwrap();
        marker_json
            .as_object_mut()
            .unwrap()
            .insert("unexpected".to_owned(), serde_json::json!(true));
        let err = IdentityMarker::from_json_bytes(&serde_json::to_vec(&marker_json).unwrap())
            .unwrap_err();
        assert!(matches!(err, MarkerReadError::Corrupt { .. }), "{err:?}");

        // Path traversal in SoftwareFile is rejected.
        let err = IdentityMarker::new(
            IdentityKind::SoftwareMlDsa87,
            sample_fp(0x01),
            StorageReference::SoftwareFile {
                file_name: "../escape.seed".to_owned(),
            },
        )
        .unwrap_err();
        assert!(matches!(err, MarkerReadError::Corrupt { .. }), "{err:?}");
    }

    #[test]
    fn marker_separates_unsupported_future_values_from_corrupt_data() {
        let unknown_format = br#"{ "format": 2, "strategy": "hardware", "algorithm": "ml_dsa_87", "fingerprint": "00", "storage": {} }"#;
        let err = IdentityMarker::from_json_bytes(unknown_format).unwrap_err();
        assert!(matches!(err, MarkerReadError::Unsupported { .. }));
        assert_eq!(err.user_message(), UNKNOWN_IDENTITY_MESSAGE);

        let unknown_strategy = br#"{ "format": 1, "strategy": "quantum_vault", "algorithm": "ml_dsa_87", "fingerprint": "00", "storage": {} }"#;
        let err = IdentityMarker::from_json_bytes(unknown_strategy).unwrap_err();
        assert!(matches!(err, MarkerReadError::Unsupported { .. }));
        assert_eq!(err.user_message(), UNKNOWN_IDENTITY_MESSAGE);

        let unknown_alg = br#"{ "format": 1, "strategy": "hardware", "algorithm": "slh_dsa_256", "fingerprint": "00", "storage": {} }"#;
        let err = IdentityMarker::from_json_bytes(unknown_alg).unwrap_err();
        assert!(matches!(err, MarkerReadError::Unsupported { .. }));
        assert_eq!(err.user_message(), UNKNOWN_IDENTITY_MESSAGE);

        let bad_combo = br#"{ "format": 1, "strategy": "software", "algorithm": "ml_dsa_65", "fingerprint": "00", "storage": {} }"#;
        let err = IdentityMarker::from_json_bytes(bad_combo).unwrap_err();
        assert!(matches!(err, MarkerReadError::Unsupported { .. }));

        // Unknown future storage.kind under format 1 (e.g., future native TPM ML-DSA)
        // must classify as Unsupported rather than Corrupt so saved state is preserved.
        let future_storage_kind = format!(
            r#"{{ "format": 1, "strategy": "hardware", "algorithm": "ml_dsa_87", "fingerprint": "{}", "storage": {{ "kind": "linux_tpm_ml_dsa", "handle": "0x81000001" }} }}"#,
            sample_fp(0x77)
        );
        let err = IdentityMarker::from_json_bytes(future_storage_kind.as_bytes()).unwrap_err();
        assert!(
            matches!(err, MarkerReadError::Unsupported { .. }),
            "{err:?}"
        );
        assert_eq!(err.user_message(), UNKNOWN_IDENTITY_MESSAGE);

        let future_win_store = format!(
            r#"{{ "format": 1, "strategy": "hybrid", "algorithm": "id_mldsa65_ecdsa_p256_sha512", "fingerprint": "{}", "storage": {{ "kind": "windows_hybrid", "p256_tpm_item": "{}", "ml_dsa_65": {{ "store": "future_vsm_ksp" }} }} }}"#,
            sample_fp(0x78),
            ItemId::random()
        );
        let err = IdentityMarker::from_json_bytes(future_win_store.as_bytes()).unwrap_err();
        assert!(
            matches!(err, MarkerReadError::Unsupported { .. }),
            "{err:?}"
        );
        assert_eq!(err.user_message(), UNKNOWN_IDENTITY_MESSAGE);

        let invalid_json = b"{ not json";
        let err = IdentityMarker::from_json_bytes(invalid_json).unwrap_err();
        assert!(matches!(err, MarkerReadError::Corrupt { .. }));
    }

    #[test]
    fn apple_envelope_guards_format_checksum_and_algorithm_before_initializer() {
        let raw_blob = b"opaque-cryptokit-enclave-blob-bytes";
        let (encoded, checksum) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, raw_blob).unwrap();

        let decoded = AppleKeyEnvelope::decode_and_verify(
            &encoded,
            AppleEnvelopeAlgorithm::MlDsa87,
            &checksum,
        )
        .unwrap();
        assert_eq!(decoded, raw_blob);

        // Wrong algorithm against marker is rejected BEFORE initializer selection.
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &encoded,
                AppleEnvelopeAlgorithm::MlDsa65,
                &checksum,
            )
            .unwrap_err(),
            AppleEnvelopeError::AlgorithmMismatch {
                expected: AppleEnvelopeAlgorithm::MlDsa65,
                actual: AppleEnvelopeAlgorithm::MlDsa87,
            }
        );

        // Swapped checksum in marker is rejected.
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &encoded,
                AppleEnvelopeAlgorithm::MlDsa87,
                &sample_checksum(0x99),
            )
            .unwrap_err(),
            AppleEnvelopeError::MarkerChecksumMismatch
        );

        // Single bit flip in blob fails checksum.
        let mut tampered = encoded.clone();
        tampered[14] ^= 0x01;
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &tampered,
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            )
            .unwrap_err(),
            AppleEnvelopeError::ChecksumMismatch
        );

        // Trailing bytes rejected.
        let mut trailing = encoded.clone();
        trailing.push(0x00);
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &trailing,
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            )
            .unwrap_err(),
            AppleEnvelopeError::TrailingBytes
        );

        // Truncated envelope rejected.
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &encoded[..encoded.len() - 1],
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            )
            .unwrap_err(),
            AppleEnvelopeError::Truncated
        );
    }
}
