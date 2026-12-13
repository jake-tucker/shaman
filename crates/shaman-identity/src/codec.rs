//! Canonical post-quantum identity encoding and strict DER `SubjectPublicKeyInfo`
//! validation (ADR-0115).
//!
//! Wire format: `01 || strategy || DER SubjectPublicKeyInfo`.
//!
//! | Strategy byte | SPKI and signature | TLS scheme | Signature bytes |
//! |---|---|---|---|
//! | `0x01` hardware | ML-DSA-87 | `0x0906` | 4627 |
//! | `0x01` hardware | ML-DSA-65 | `0x0905` | 3309 |
//! | `0x02` hybrid | `id-MLDSA65-ECDSA-P256-SHA512` | `0xFE45` | 3309 + strict DER ECDSA (<= 3381) |
//! | `0x03` software | ML-DSA-87 | `0x0906` | 4627 |

use std::fmt;

use crate::{
    fingerprint::Fingerprint,
    p256::{
        P256_ECDSA_MAX_DER_LEN, P256_ECDSA_MIN_DER_LEN, P256_UNCOMPRESSED_POINT_LEN,
        P256PointError, P256PublicKey,
    },
};

/// Canonical identity format version byte (`0x01`).
pub const FORMAT_V1: u8 = 0x01;

/// Raw FIPS 204 ML-DSA-65 public key length in bytes.
pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1952;

/// Raw FIPS 204 ML-DSA-87 public key length in bytes.
pub const ML_DSA_87_PUBLIC_KEY_LEN: usize = 2592;

/// Raw RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512` public key length (`1952 + 65`).
pub const COMPOSITE_PUBLIC_KEY_LEN: usize = ML_DSA_65_PUBLIC_KEY_LEN + P256_UNCOMPRESSED_POINT_LEN;

/// Canonical DER `SubjectPublicKeyInfo` length for ML-DSA-65 (`22 + 1952`).
pub const ML_DSA_65_SPKI_LEN: usize = 1974;

/// Canonical DER `SubjectPublicKeyInfo` length for ML-DSA-87 (`22 + 2592`).
pub const ML_DSA_87_SPKI_LEN: usize = 2614;

/// Canonical DER `SubjectPublicKeyInfo` length for `id-MLDSA65-ECDSA-P256-SHA512` (`21 + 2017`).
pub const COMPOSITE_SPKI_LEN: usize = 2038;

/// Canonical identity byte length for ML-DSA-65 (`2 + 1974`).
pub const ML_DSA_65_CANONICAL_LEN: usize = 2 + ML_DSA_65_SPKI_LEN;

/// Canonical identity byte length for ML-DSA-87 (`2 + 2614`).
pub const ML_DSA_87_CANONICAL_LEN: usize = 2 + ML_DSA_87_SPKI_LEN;

/// Canonical identity byte length for `id-MLDSA65-ECDSA-P256-SHA512` (`2 + 2038`).
pub const COMPOSITE_CANONICAL_LEN: usize = 2 + COMPOSITE_SPKI_LEN;

/// Largest valid canonical identity byte length across all four rows (ML-DSA-87).
pub const MAX_CANONICAL_IDENTITY_LEN: usize = ML_DSA_87_CANONICAL_LEN;

/// Exact pure ML-DSA-65 signature length in bytes.
pub const ML_DSA_65_SIGNATURE_LEN: usize = 3309;

/// Exact pure ML-DSA-87 signature length in bytes.
pub const ML_DSA_87_SIGNATURE_LEN: usize = 4627;

/// Minimum composite signature length (`3309 + 8`).
pub const COMPOSITE_SIGNATURE_MIN_LEN: usize = ML_DSA_65_SIGNATURE_LEN + P256_ECDSA_MIN_DER_LEN;

/// Maximum composite signature length (`3309 + 72`).
pub const COMPOSITE_SIGNATURE_MAX_LEN: usize = ML_DSA_65_SIGNATURE_LEN + P256_ECDSA_MAX_DER_LEN;

/// RFC 9881 OID `id-ml-dsa-65` (`2.16.840.1.101.3.4.3.18`) value octets.
const OID_ML_DSA_65: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12];

/// RFC 9881 OID `id-ml-dsa-87` (`2.16.840.1.101.3.4.3.19`) value octets.
const OID_ML_DSA_87: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13];

/// RFC 10073 OID `id-MLDSA65-ECDSA-P256-SHA512` (`1.3.6.1.5.5.7.6.45`) value octets.
const OID_COMPOSITE_MLDSA65_ECDSA_P256_SHA512: &[u8] =
    &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x06, 0x2d];

/// Fixed 22-byte canonical DER prefix for an RFC 9881 ML-DSA-65 `SubjectPublicKeyInfo`.
const ML_DSA_65_SPKI_PREFIX: [u8; 22] = [
    0x30, 0x82, 0x07, 0xb2, // SEQUENCE (1970 bytes)
    0x30, 0x0b, // AlgorithmIdentifier SEQUENCE (11 bytes, parameters absent)
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12, // OID id-ml-dsa-65
    0x03, 0x82, 0x07, 0xa1, 0x00, // BIT STRING (1953 bytes, 0 unused bits)
];

/// Fixed 22-byte canonical DER prefix for an RFC 9881 ML-DSA-87 `SubjectPublicKeyInfo`.
const ML_DSA_87_SPKI_PREFIX: [u8; 22] = [
    0x30, 0x82, 0x0a, 0x32, // SEQUENCE (2610 bytes)
    0x30, 0x0b, // AlgorithmIdentifier SEQUENCE (11 bytes, parameters absent)
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13, // OID id-ml-dsa-87
    0x03, 0x82, 0x0a, 0x21, 0x00, // BIT STRING (2593 bytes, 0 unused bits)
];

/// Fixed 21-byte canonical DER prefix for an RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512` `SubjectPublicKeyInfo`.
const COMPOSITE_SPKI_PREFIX: [u8; 21] = [
    0x30, 0x82, 0x07, 0xf2, // SEQUENCE (2034 bytes)
    0x30, 0x0a, // AlgorithmIdentifier SEQUENCE (10 bytes, parameters absent)
    0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x06,
    0x2d, // OID id-MLDSA65-ECDSA-P256-SHA512
    0x03, 0x82, 0x07, 0xe2, 0x00, // BIT STRING (2018 bytes, 0 unused bits)
];

/// How a machine declares that it keeps the private key(s) of an identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IdentityStrategy {
    /// Hardware-resident ML-DSA key (`0x01`).
    Hardware = 0x01,
    /// Software ML-DSA-65 combined with hardware P-256 (`0x02`).
    Hybrid = 0x02,
    /// Software-resident ML-DSA-87 key (`0x03`).
    Software = 0x03,
}

impl IdentityStrategy {
    /// The canonical wire byte for this strategy.
    pub const fn to_byte(self) -> u8 {
        self as u8
    }

    /// Parses a strategy byte, returning `UnsupportedStrategy` for unknown tags.
    pub const fn from_byte(byte: u8) -> Result<Self, DecodeError> {
        match byte {
            0x01 => Ok(Self::Hardware),
            0x02 => Ok(Self::Hybrid),
            0x03 => Ok(Self::Software),
            other => Err(DecodeError::UnsupportedStrategy(other)),
        }
    }

    /// Canonical lowercase label for diagnostics and persistence.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hardware => "hardware",
            Self::Hybrid => "hybrid",
            Self::Software => "software",
        }
    }
}

impl fmt::Display for IdentityStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The SPKI and signature algorithm of a canonical identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IdentityAlgorithm {
    /// RFC 9881 pure ML-DSA-87 (`2.16.840.1.101.3.4.3.19`).
    MlDsa87,
    /// RFC 9881 pure ML-DSA-65 (`2.16.840.1.101.3.4.3.18`).
    MlDsa65,
    /// RFC 10073 composite `id-MLDSA65-ECDSA-P256-SHA512` (`1.3.6.1.5.5.7.6.45`).
    MlDsa65EcdsaP256Sha512,
}

impl IdentityAlgorithm {
    /// Dotted-decimal OID string.
    pub const fn oid_str(self) -> &'static str {
        match self {
            Self::MlDsa87 => "2.16.840.1.101.3.4.3.19",
            Self::MlDsa65 => "2.16.840.1.101.3.4.3.18",
            Self::MlDsa65EcdsaP256Sha512 => "1.3.6.1.5.5.7.6.45",
        }
    }

    /// The single TLS 1.3 signature scheme bound to this algorithm.
    pub const fn tls_scheme(self) -> TlsSignatureScheme {
        match self {
            Self::MlDsa87 => TlsSignatureScheme::MlDsa87,
            Self::MlDsa65 => TlsSignatureScheme::MlDsa65,
            Self::MlDsa65EcdsaP256Sha512 => {
                TlsSignatureScheme::ShamanCompositeMlDsa65EcdsaP256Sha512
            }
        }
    }

    /// Inclusive `(min, max)` valid signature byte lengths for this algorithm.
    pub const fn signature_len_bounds(self) -> (usize, usize) {
        match self {
            Self::MlDsa87 => (ML_DSA_87_SIGNATURE_LEN, ML_DSA_87_SIGNATURE_LEN),
            Self::MlDsa65 => (ML_DSA_65_SIGNATURE_LEN, ML_DSA_65_SIGNATURE_LEN),
            Self::MlDsa65EcdsaP256Sha512 => {
                (COMPOSITE_SIGNATURE_MIN_LEN, COMPOSITE_SIGNATURE_MAX_LEN)
            }
        }
    }

    /// Human-readable algorithm name matching the specification.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MlDsa87 => "ML-DSA-87",
            Self::MlDsa65 => "ML-DSA-65",
            Self::MlDsa65EcdsaP256Sha512 => "id-MLDSA65-ECDSA-P256-SHA512",
        }
    }
}

impl fmt::Display for IdentityAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// TLS 1.3 signature scheme code points accepted by Shaman.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum TlsSignatureScheme {
    /// IANA registered `mldsa65` (`0x0905`).
    MlDsa65 = 0x0905,
    /// IANA registered `mldsa87` (`0x0906`).
    MlDsa87 = 0x0906,
    /// Shaman private-use scheme for RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512` (`0xFE45`).
    ///
    /// Uses `0xFE45` (private-use range `0xFE00..=0xFFFF`, matching RFC 10073 OID
    /// arc `.45`) rather than `0xFE01` because `rustls 0.23.49`'s
    /// `SignatureScheme::supported_in_tls13()` unconditionally filters out any
    /// scheme whose low byte is `0x00`, `0x01`, or `0x02` (`Anonymous`, `RSA`,
    /// `DSA`).
    ShamanCompositeMlDsa65EcdsaP256Sha512 = 0xFE45,
}

impl TlsSignatureScheme {
    /// All TLS signature schemes offered and verified by every Shaman endpoint.
    pub const ALL: [Self; 3] = [
        Self::MlDsa87,
        Self::MlDsa65,
        Self::ShamanCompositeMlDsa65EcdsaP256Sha512,
    ];

    /// The 16-bit TLS SignatureScheme wire value.
    pub const fn to_u16(self) -> u16 {
        self as u16
    }

    /// Parses a 16-bit TLS SignatureScheme wire value.
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            0x0905 => Some(Self::MlDsa65),
            0x0906 => Some(Self::MlDsa87),
            0xFE45 => Some(Self::ShamanCompositeMlDsa65EcdsaP256Sha512),
            _ => None,
        }
    }
}

/// One of the four valid `(strategy, algorithm)` rows in the specification table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IdentityKind {
    /// `0x01` hardware + ML-DSA-87 (`0x0906`).
    HardwareMlDsa87,
    /// `0x01` hardware + ML-DSA-65 (`0x0905`).
    HardwareMlDsa65,
    /// `0x02` hybrid + `id-MLDSA65-ECDSA-P256-SHA512` (`0xFE45`).
    HybridMlDsa65EcdsaP256Sha512,
    /// `0x03` software + ML-DSA-87 (`0x0906`).
    SoftwareMlDsa87,
}

impl IdentityKind {
    /// All four valid rows in preference order.
    pub const ALL: [Self; 4] = [
        Self::HardwareMlDsa87,
        Self::HardwareMlDsa65,
        Self::HybridMlDsa65EcdsaP256Sha512,
        Self::SoftwareMlDsa87,
    ];

    /// Combines a strategy and algorithm if they form one of the four allowed rows.
    pub const fn from_parts(
        strategy: IdentityStrategy,
        algorithm: IdentityAlgorithm,
    ) -> Option<Self> {
        match (strategy, algorithm) {
            (IdentityStrategy::Hardware, IdentityAlgorithm::MlDsa87) => Some(Self::HardwareMlDsa87),
            (IdentityStrategy::Hardware, IdentityAlgorithm::MlDsa65) => Some(Self::HardwareMlDsa65),
            (IdentityStrategy::Hybrid, IdentityAlgorithm::MlDsa65EcdsaP256Sha512) => {
                Some(Self::HybridMlDsa65EcdsaP256Sha512)
            }
            (IdentityStrategy::Software, IdentityAlgorithm::MlDsa87) => Some(Self::SoftwareMlDsa87),
            _ => None,
        }
    }

    /// Declared strategy for this row.
    pub const fn strategy(self) -> IdentityStrategy {
        match self {
            Self::HardwareMlDsa87 | Self::HardwareMlDsa65 => IdentityStrategy::Hardware,
            Self::HybridMlDsa65EcdsaP256Sha512 => IdentityStrategy::Hybrid,
            Self::SoftwareMlDsa87 => IdentityStrategy::Software,
        }
    }

    /// Public key and signature algorithm for this row.
    pub const fn algorithm(self) -> IdentityAlgorithm {
        match self {
            Self::HardwareMlDsa87 | Self::SoftwareMlDsa87 => IdentityAlgorithm::MlDsa87,
            Self::HardwareMlDsa65 => IdentityAlgorithm::MlDsa65,
            Self::HybridMlDsa65EcdsaP256Sha512 => IdentityAlgorithm::MlDsa65EcdsaP256Sha512,
        }
    }

    /// TLS signature scheme bound to this row.
    pub const fn tls_scheme(self) -> TlsSignatureScheme {
        self.algorithm().tls_scheme()
    }
}

/// Specific structural defect inside damaged canonical identity bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DamageReason {
    /// Input was empty or truncated before the header or DER body finished.
    Truncated,
    /// Trailing bytes appeared after the DER `SubjectPublicKeyInfo`.
    TrailingBytes,
    /// The DER TLV structure or length encoding was malformed or non-canonical.
    NonCanonicalDer,
    /// A known algorithm OID carried unexpected `AlgorithmIdentifier` parameters.
    UnexpectedAlgorithmParameters,
    /// The `subjectPublicKey` `BIT STRING` declared non-zero unused trailing bits.
    NonZeroUnusedBits,
    /// The public key bit string did not match the algorithm's exact byte length.
    WrongPublicKeyLength,
    /// The P-256 half of a composite public key was invalid, compressed, or off-curve.
    InvalidP256Point(P256PointError),
}

impl fmt::Display for DamageReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("canonical identity is truncated"),
            Self::TrailingBytes => f.write_str("canonical identity has trailing bytes"),
            Self::NonCanonicalDer => f.write_str("SubjectPublicKeyInfo is not valid canonical DER"),
            Self::UnexpectedAlgorithmParameters => {
                f.write_str("AlgorithmIdentifier must omit parameters for this algorithm")
            }
            Self::NonZeroUnusedBits => {
                f.write_str("subjectPublicKey BIT STRING must have zero unused bits")
            }
            Self::WrongPublicKeyLength => {
                f.write_str("subjectPublicKey length does not match algorithm")
            }
            Self::InvalidP256Point(err) => write!(f, "invalid composite P-256 public key: {err}"),
        }
    }
}

/// Why decoding a canonical identity failed, separating unsupported future/legacy
/// identities from structurally damaged input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Format version byte is not `0x01`.
    UnsupportedFormat(u8),
    /// Strategy byte is not one of `0x01`, `0x02`, `0x03`.
    UnsupportedStrategy(u8),
    /// Well-formed DER SPKI names an algorithm OID Shaman does not accept.
    UnsupportedAlgorithm,
    /// Both strategy and algorithm are known, but their pairing is not one of the four allowed rows.
    UnsupportedCombination {
        strategy: IdentityStrategy,
        algorithm: IdentityAlgorithm,
    },
    /// Input is structurally malformed, truncated, non-canonical DER, or holds an invalid key.
    Damaged(DamageReason),
}

impl DecodeError {
    /// Returns `true` when the input is well-formed enough to identify an
    /// unsupported format, strategy, algorithm, or combination (as opposed to damaged bytes).
    pub const fn is_unsupported(&self) -> bool {
        matches!(
            self,
            Self::UnsupportedFormat(_)
                | Self::UnsupportedStrategy(_)
                | Self::UnsupportedAlgorithm
                | Self::UnsupportedCombination { .. }
        )
    }

    /// Returns `true` when the input is structurally damaged or non-canonical.
    pub const fn is_damaged(&self) -> bool {
        matches!(self, Self::Damaged(_))
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat(version) => {
                write!(f, "unsupported identity format version 0x{version:02x}")
            }
            Self::UnsupportedStrategy(tag) => {
                write!(f, "unsupported identity strategy tag 0x{tag:02x}")
            }
            Self::UnsupportedAlgorithm => f.write_str("unsupported identity public key algorithm"),
            Self::UnsupportedCombination {
                strategy,
                algorithm,
            } => write!(
                f,
                "unsupported identity combination: strategy {strategy} with algorithm {algorithm}"
            ),
            Self::Damaged(reason) => reason.fmt(f),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Borrowed view of the validated raw public key material inside a [`CanonicalIdentity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicKeyMaterial<'a> {
    MlDsa87(&'a [u8; ML_DSA_87_PUBLIC_KEY_LEN]),
    MlDsa65(&'a [u8; ML_DSA_65_PUBLIC_KEY_LEN]),
    Composite {
        ml_dsa_65: &'a [u8; ML_DSA_65_PUBLIC_KEY_LEN],
        p256_uncompressed: &'a [u8; P256_UNCOMPRESSED_POINT_LEN],
    },
}

/// A validated canonical public identity (`01 || strategy || canonical DER SPKI`).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CanonicalIdentity {
    bytes: Vec<u8>,
    kind: IdentityKind,
    fingerprint: Fingerprint,
}

impl CanonicalIdentity {
    /// Decodes and strictly validates canonical identity bytes (`01 || strategy || DER SPKI`).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let Some(&format) = bytes.first() else {
            return Err(DecodeError::Damaged(DamageReason::Truncated));
        };
        if format != FORMAT_V1 {
            return Err(DecodeError::UnsupportedFormat(format));
        }
        let Some(&strategy) = bytes.get(1) else {
            return Err(DecodeError::Damaged(DamageReason::Truncated));
        };
        Self::from_parts(format, strategy, &bytes[2..])
    }

    /// Combines a declared `(format, strategy)` pair with a canonical DER
    /// `SubjectPublicKeyInfo` (such as from an RFC 9925 unsigned X.509 leaf).
    ///
    /// Under format `0x01`, structural DER SPKI validity is checked before
    /// classifying unknown strategy bytes so truncated or corrupt inputs fail
    /// as [`DecodeError::Damaged`] rather than [`DecodeError::UnsupportedStrategy`].
    pub fn from_parts(format: u8, strategy: u8, spki_der: &[u8]) -> Result<Self, DecodeError> {
        if format != FORMAT_V1 {
            return Err(DecodeError::UnsupportedFormat(format));
        }
        let parsed = parse_canonical_spki_structure(spki_der)?;
        let strategy = IdentityStrategy::from_byte(strategy)?;
        Self::from_parsed_spki(strategy, spki_der, parsed)
    }

    /// Combines a validated [`IdentityStrategy`] with a canonical DER `SubjectPublicKeyInfo`.
    pub fn from_spki(strategy: IdentityStrategy, spki_der: &[u8]) -> Result<Self, DecodeError> {
        let parsed = parse_canonical_spki_structure(spki_der)?;
        Self::from_parsed_spki(strategy, spki_der, parsed)
    }

    fn from_parsed_spki(
        strategy: IdentityStrategy,
        spki_der: &[u8],
        parsed: ParsedSpki<'_>,
    ) -> Result<Self, DecodeError> {
        let algorithm = validate_parsed_spki(spki_der, parsed)?;
        let Some(kind) = IdentityKind::from_parts(strategy, algorithm) else {
            return Err(DecodeError::UnsupportedCombination {
                strategy,
                algorithm,
            });
        };

        let mut bytes = Vec::with_capacity(2 + spki_der.len());
        bytes.push(FORMAT_V1);
        bytes.push(strategy.to_byte());
        bytes.extend_from_slice(spki_der);
        let fingerprint = Fingerprint::compute(&bytes);
        Ok(Self {
            bytes,
            kind,
            fingerprint,
        })
    }

    /// Encodes a `01 hardware` ML-DSA-87 canonical identity from its 2592-byte public key.
    pub fn hardware_ml_dsa_87(public_key: &[u8; ML_DSA_87_PUBLIC_KEY_LEN]) -> Self {
        Self::encode_ml_dsa_87(IdentityStrategy::Hardware, public_key)
    }

    /// Encodes a `01 hardware` ML-DSA-65 canonical identity from its 1952-byte public key.
    pub fn hardware_ml_dsa_65(public_key: &[u8; ML_DSA_65_PUBLIC_KEY_LEN]) -> Self {
        let mut bytes = Vec::with_capacity(ML_DSA_65_CANONICAL_LEN);
        bytes.push(FORMAT_V1);
        bytes.push(IdentityStrategy::Hardware.to_byte());
        bytes.extend_from_slice(&ML_DSA_65_SPKI_PREFIX);
        bytes.extend_from_slice(public_key);
        let fingerprint = Fingerprint::compute(&bytes);
        Self {
            bytes,
            kind: IdentityKind::HardwareMlDsa65,
            fingerprint,
        }
    }

    /// Encodes a `02 hybrid` RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512` canonical identity.
    pub fn hybrid(
        ml_dsa_65_public_key: &[u8; ML_DSA_65_PUBLIC_KEY_LEN],
        p256_public_key: P256PublicKey,
    ) -> Self {
        let mut bytes = Vec::with_capacity(COMPOSITE_CANONICAL_LEN);
        bytes.push(FORMAT_V1);
        bytes.push(IdentityStrategy::Hybrid.to_byte());
        bytes.extend_from_slice(&COMPOSITE_SPKI_PREFIX);
        bytes.extend_from_slice(ml_dsa_65_public_key);
        bytes.extend_from_slice(p256_public_key.as_uncompressed());
        let fingerprint = Fingerprint::compute(&bytes);
        Self {
            bytes,
            kind: IdentityKind::HybridMlDsa65EcdsaP256Sha512,
            fingerprint,
        }
    }

    /// Encodes a `03 software` ML-DSA-87 canonical identity from its 2592-byte public key.
    pub fn software_ml_dsa_87(public_key: &[u8; ML_DSA_87_PUBLIC_KEY_LEN]) -> Self {
        Self::encode_ml_dsa_87(IdentityStrategy::Software, public_key)
    }

    fn encode_ml_dsa_87(
        strategy: IdentityStrategy,
        public_key: &[u8; ML_DSA_87_PUBLIC_KEY_LEN],
    ) -> Self {
        let kind = match strategy {
            IdentityStrategy::Hardware => IdentityKind::HardwareMlDsa87,
            IdentityStrategy::Software => IdentityKind::SoftwareMlDsa87,
            IdentityStrategy::Hybrid => unreachable!("ML-DSA-87 is never hybrid"),
        };
        let mut bytes = Vec::with_capacity(ML_DSA_87_CANONICAL_LEN);
        bytes.push(FORMAT_V1);
        bytes.push(strategy.to_byte());
        bytes.extend_from_slice(&ML_DSA_87_SPKI_PREFIX);
        bytes.extend_from_slice(public_key);
        let fingerprint = Fingerprint::compute(&bytes);
        Self {
            bytes,
            kind,
            fingerprint,
        }
    }

    /// The canonical identity bytes (`01 || strategy || canonical DER SPKI`).
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The format version byte (`0x01`).
    pub const fn format(&self) -> u8 {
        FORMAT_V1
    }

    /// The declared identity strategy.
    pub const fn strategy(&self) -> IdentityStrategy {
        self.kind.strategy()
    }

    /// The identity's SPKI and signature algorithm.
    pub const fn algorithm(&self) -> IdentityAlgorithm {
        self.kind.algorithm()
    }

    /// The exact specification row (`(strategy, algorithm)`).
    pub const fn kind(&self) -> IdentityKind {
        self.kind
    }

    /// The single TLS 1.3 signature scheme bound to this identity.
    pub const fn tls_scheme(&self) -> TlsSignatureScheme {
        self.kind.tls_scheme()
    }

    /// The canonical DER `SubjectPublicKeyInfo` portion (`&self.as_bytes()[2..]`).
    pub fn spki_der(&self) -> &[u8] {
        &self.bytes[2..]
    }

    /// The full 32-byte BLAKE3-256 fingerprint of this canonical identity.
    pub const fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    /// Borrowed view of the validated raw public key material inside this identity.
    pub fn public_key_material(&self) -> PublicKeyMaterial<'_> {
        let spki = self.spki_der();
        match self.kind {
            IdentityKind::HardwareMlDsa87 | IdentityKind::SoftwareMlDsa87 => {
                let raw: &[u8; ML_DSA_87_PUBLIC_KEY_LEN] = spki[ML_DSA_87_SPKI_PREFIX.len()..]
                    .try_into()
                    .expect("validated ML-DSA-87 SPKI length");
                PublicKeyMaterial::MlDsa87(raw)
            }
            IdentityKind::HardwareMlDsa65 => {
                let raw: &[u8; ML_DSA_65_PUBLIC_KEY_LEN] = spki[ML_DSA_65_SPKI_PREFIX.len()..]
                    .try_into()
                    .expect("validated ML-DSA-65 SPKI length");
                PublicKeyMaterial::MlDsa65(raw)
            }
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
                let payload = &spki[COMPOSITE_SPKI_PREFIX.len()..];
                let (mldsa, p256) = payload.split_at(ML_DSA_65_PUBLIC_KEY_LEN);
                PublicKeyMaterial::Composite {
                    ml_dsa_65: mldsa.try_into().expect("validated ML-DSA-65 half"),
                    p256_uncompressed: p256.try_into().expect("validated P-256 half"),
                }
            }
        }
    }
}

impl fmt::Debug for CanonicalIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanonicalIdentity")
            .field("strategy", &self.strategy())
            .field("algorithm", &self.algorithm())
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// Encodes a raw 1952-byte ML-DSA-65 public key into canonical RFC 9881 DER SPKI.
pub fn encode_ml_dsa_65_spki(public_key: &[u8; ML_DSA_65_PUBLIC_KEY_LEN]) -> Vec<u8> {
    let mut spki = Vec::with_capacity(ML_DSA_65_SPKI_LEN);
    spki.extend_from_slice(&ML_DSA_65_SPKI_PREFIX);
    spki.extend_from_slice(public_key);
    spki
}

/// Encodes a raw 2592-byte ML-DSA-87 public key into canonical RFC 9881 DER SPKI.
pub fn encode_ml_dsa_87_spki(public_key: &[u8; ML_DSA_87_PUBLIC_KEY_LEN]) -> Vec<u8> {
    let mut spki = Vec::with_capacity(ML_DSA_87_SPKI_LEN);
    spki.extend_from_slice(&ML_DSA_87_SPKI_PREFIX);
    spki.extend_from_slice(public_key);
    spki
}

/// Encodes an ML-DSA-65 public key and validated P-256 point into canonical RFC 10073 DER SPKI.
pub fn encode_composite_spki(
    ml_dsa_65_public_key: &[u8; ML_DSA_65_PUBLIC_KEY_LEN],
    p256_public_key: P256PublicKey,
) -> Vec<u8> {
    let mut spki = Vec::with_capacity(COMPOSITE_SPKI_LEN);
    spki.extend_from_slice(&COMPOSITE_SPKI_PREFIX);
    spki.extend_from_slice(ml_dsa_65_public_key);
    spki.extend_from_slice(p256_public_key.as_uncompressed());
    spki
}

/// Structurally validated DER `SubjectPublicKeyInfo` fields.
struct ParsedSpki<'a> {
    oid_bytes: &'a [u8],
    has_params: bool,
    unused_bits: u8,
    key_bytes: &'a [u8],
}

/// Strictly parses a DER `SubjectPublicKeyInfo` container without yet
/// interpreting the algorithm OID, returning [`DecodeError::Damaged`] for any
/// truncation, trailing bytes, or non-canonical DER.
fn parse_canonical_spki_structure(spki: &[u8]) -> Result<ParsedSpki<'_>, DecodeError> {
    if spki.is_empty() {
        return Err(DecodeError::Damaged(DamageReason::Truncated));
    }

    // Outer SEQUENCE { algorithm AlgorithmIdentifier, subjectPublicKey BIT STRING }
    let (spki_body, trailing) = read_der_tlv(spki, 0x30)?;
    if !trailing.is_empty() {
        return Err(DecodeError::Damaged(DamageReason::TrailingBytes));
    }

    // AlgorithmIdentifier SEQUENCE { algorithm OBJECT IDENTIFIER, parameters ANY OPTIONAL }
    let (alg_body, after_alg) = read_der_tlv(spki_body, 0x30)?;
    let (oid_bytes, alg_params) = read_der_tlv(alg_body, 0x06)?;
    if !is_valid_der_oid(oid_bytes) {
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    }
    let has_params = if alg_params.is_empty() {
        false
    } else {
        // Ensure parameters, if present (e.g. for an unknown algorithm), are one valid DER TLV.
        let (_, params_trailing) = read_any_der_tlv(alg_params)?;
        if !params_trailing.is_empty() {
            return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
        }
        true
    };

    // subjectPublicKey BIT STRING
    let (bit_string_body, after_key) = read_der_tlv(after_alg, 0x03)?;
    if !after_key.is_empty() {
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    }
    let Some((&unused_bits, key_bytes)) = bit_string_body.split_first() else {
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    };
    if unused_bits > 7 {
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    }
    // DER requires unused trailing bits to be zero, and empty bit strings cannot have unused bits.
    if unused_bits != 0 {
        let Some(&last_byte) = key_bytes.last() else {
            return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
        };
        let mask = (1u8 << unused_bits) - 1;
        if (last_byte & mask) != 0 {
            return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
        }
    }

    Ok(ParsedSpki {
        oid_bytes,
        has_params,
        unused_bits,
        key_bytes,
    })
}

/// Identifies and validates the algorithm-specific requirements of a structurally
/// valid DER `SubjectPublicKeyInfo`.
fn validate_parsed_spki(
    spki: &[u8],
    parsed: ParsedSpki<'_>,
) -> Result<IdentityAlgorithm, DecodeError> {
    let ParsedSpki {
        oid_bytes,
        has_params,
        unused_bits,
        key_bytes,
    } = parsed;

    // Identify the algorithm OID; any well-formed SPKI with another OID is UnsupportedAlgorithm.
    let algorithm = if oid_bytes == OID_ML_DSA_87 {
        IdentityAlgorithm::MlDsa87
    } else if oid_bytes == OID_ML_DSA_65 {
        IdentityAlgorithm::MlDsa65
    } else if oid_bytes == OID_COMPOSITE_MLDSA65_ECDSA_P256_SHA512 {
        IdentityAlgorithm::MlDsa65EcdsaP256Sha512
    } else {
        return Err(DecodeError::UnsupportedAlgorithm);
    };

    // RFC 9881 and RFC 10073 forbid AlgorithmIdentifier parameters and require byte-aligned keys.
    if has_params {
        return Err(DecodeError::Damaged(
            DamageReason::UnexpectedAlgorithmParameters,
        ));
    }
    if unused_bits != 0 {
        return Err(DecodeError::Damaged(DamageReason::NonZeroUnusedBits));
    }

    match algorithm {
        IdentityAlgorithm::MlDsa87 => {
            if key_bytes.len() != ML_DSA_87_PUBLIC_KEY_LEN {
                return Err(DecodeError::Damaged(DamageReason::WrongPublicKeyLength));
            }
            debug_assert_eq!(&spki[..ML_DSA_87_SPKI_PREFIX.len()], &ML_DSA_87_SPKI_PREFIX);
        }
        IdentityAlgorithm::MlDsa65 => {
            if key_bytes.len() != ML_DSA_65_PUBLIC_KEY_LEN {
                return Err(DecodeError::Damaged(DamageReason::WrongPublicKeyLength));
            }
            debug_assert_eq!(&spki[..ML_DSA_65_SPKI_PREFIX.len()], &ML_DSA_65_SPKI_PREFIX);
        }
        IdentityAlgorithm::MlDsa65EcdsaP256Sha512 => {
            if key_bytes.len() != COMPOSITE_PUBLIC_KEY_LEN {
                return Err(DecodeError::Damaged(DamageReason::WrongPublicKeyLength));
            }
            let p256_bytes = &key_bytes[ML_DSA_65_PUBLIC_KEY_LEN..];
            P256PublicKey::from_uncompressed(p256_bytes)
                .map_err(|err| DecodeError::Damaged(DamageReason::InvalidP256Point(err)))?;
            debug_assert_eq!(&spki[..COMPOSITE_SPKI_PREFIX.len()], &COMPOSITE_SPKI_PREFIX);
        }
    }

    Ok(algorithm)
}

/// Reads a single strict canonical DER TLV expecting `expected_tag`.
fn read_der_tlv(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), DecodeError> {
    let Some(&tag) = input.first() else {
        return Err(DecodeError::Damaged(DamageReason::Truncated));
    };
    if tag != expected_tag {
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    }
    read_der_length_and_value(&input[1..])
}

/// Reads a single strict canonical DER TLV with any single-byte tag.
fn read_any_der_tlv(input: &[u8]) -> Result<(&[u8], &[u8]), DecodeError> {
    let Some(&tag) = input.first() else {
        return Err(DecodeError::Damaged(DamageReason::Truncated));
    };
    // High-tag-number form (low 5 bits all 1) is never used in valid SPKI AlgorithmIdentifier parameters.
    if (tag & 0x1f) == 0x1f {
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    }
    read_der_length_and_value(&input[1..])
}

/// Parses a strict canonical DER definite length and slices `(value, rest)`.
fn read_der_length_and_value(input: &[u8]) -> Result<(&[u8], &[u8]), DecodeError> {
    let Some(&first) = input.first() else {
        return Err(DecodeError::Damaged(DamageReason::Truncated));
    };
    let (len, header_len) = if first < 0x80 {
        (usize::from(first), 1usize)
    } else if first == 0x80 || first == 0xff {
        // Indefinite length (0x80) and reserved (0xff) are forbidden in DER.
        return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
    } else {
        let count = usize::from(first & 0x7f);
        if count > 4 {
            return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
        }
        if input.len() < 1 + count {
            return Err(DecodeError::Damaged(DamageReason::Truncated));
        }
        let len_bytes = &input[1..1 + count];
        // Leading zero octet in long-form length is non-canonical DER.
        if len_bytes[0] == 0 {
            return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
        }
        let mut len = 0usize;
        for &b in len_bytes {
            len = (len << 8) | usize::from(b);
        }
        // Lengths < 128 MUST use short form in DER.
        if len < 0x80 {
            return Err(DecodeError::Damaged(DamageReason::NonCanonicalDer));
        }
        (len, 1 + count)
    };

    let rest = &input[header_len..];
    if rest.len() < len {
        return Err(DecodeError::Damaged(DamageReason::Truncated));
    }
    Ok(rest.split_at(len))
}

/// Checks canonical DER encoding of an OID's value octets.
fn is_valid_der_oid(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    // First subidentifier must be valid (cannot end with continuation bit set),
    // and every subsequent base-128 subidentifier must be minimally encoded (no leading 0x80).
    let mut i = 0;
    while i < bytes.len() {
        // First byte of a multi-byte base-128 subidentifier must not be 0x80.
        if bytes[i] == 0x80 {
            return false;
        }
        while i < bytes.len() && (bytes[i] & 0x80) != 0 {
            i += 1;
        }
        if i >= bytes.len() {
            // Last byte had continuation bit set.
            return false;
        }
        i += 1;
    }
    true
}
