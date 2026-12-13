//! RFC 9925 unsigned X.509 v3 leaf certificate profile for Shaman post-quantum
//! mutual TLS 1.3 (ADR-0115).
//!
//! Private profile rules:
//! - Total DER length `<= 4096` bytes (`MAX_UNSIGNED_LEAF_DER_LEN`), single leaf
//!   only (no certificate chains).
//! - X.509 v3 (`version = 2`), strict canonical DER, no trailing bytes, no
//!   `issuerUniqueID` / `subjectUniqueID`.
//! - Both `tbsCertificate.signature` and `Certificate.signatureAlgorithm` MUST
//!   be RFC 9925 `id-alg-unsigned` (`1.3.6.1.5.5.7.6.36`) with parameters absent.
//! - `Certificate.signatureValue` MUST be an empty `BIT STRING` (`03 01 00`).
//! - `extensions` MUST contain **exact count = 1** extension:
//!   - OID `2.25.249296541580861452721866263687334012414`
//!   - `critical = TRUE` (`01 01 FF`)
//!   - `extnValue` (`04 04`) containing DER `OCTET STRING` `04 02 <format> <strategy>`
//! - Combine `(format, strategy)` from that extension with the leaf's canonical
//!   DER `SubjectPublicKeyInfo` via [`CanonicalIdentity::from_parts`].
//! - For enrolment client leaves only, `subject` carries a single `CommonName`
//!   (`2.5.4.3`, `UTF8String`) formatted as `shaman-invite-<43 base64url chars>`.
//!   Regular client leaves have an empty subject; server leaves carry no
//!   `shaman-invite-` common name.

use std::fmt;

use rustls::pki_types::CertificateDer;
use shaman_identity::{CanonicalIdentity, DecodeError};

use crate::{
    SERVING_IDENTITY_NAME,
    invite_v2::{ENROLLMENT_CN_PREFIX, InviteToken},
};

/// Maximum accepted DER length of an RFC 9925 unsigned leaf certificate.
pub const MAX_UNSIGNED_LEAF_DER_LEN: usize = 4096;

/// RFC 9925 `id-alg-unsigned` OID (`1.3.6.1.5.5.7.6.36`).
pub const ID_ALG_UNSIGNED_OID_STR: &str = "1.3.6.1.5.5.7.6.36";

/// RFC 9925 §3.2 `id-rdna-unsigned` placeholder issuer RDN OID (`1.3.6.1.5.5.7.25.1`).
pub const ID_RDNA_UNSIGNED_OID_STR: &str = "1.3.6.1.5.5.7.25.1";

/// Shaman private critical extension OID carrying `(format, strategy)`.
pub const SHAMAN_IDENTITY_EXT_OID_STR: &str = "2.25.249296541580861452721866263687334012414";

/// Exact canonical DER `AlgorithmIdentifier` for RFC 9925 `id-alg-unsigned`
/// (`1.3.6.1.5.5.7.6.36`, parameters absent).
const ID_ALG_UNSIGNED_ALG_ID: [u8; 12] = [
    0x30, 0x0a, // SEQUENCE (10)
    0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x06, 0x24, // OID 1.3.6.1.5.5.7.6.36
];

/// Exact canonical DER empty `BIT STRING` for RFC 9925 `signatureValue`.
const EMPTY_BIT_STRING: [u8; 3] = [0x03, 0x01, 0x00];

/// DER value octets of OID `2.25.249296541580861452721866263687334012414`
/// (UUID `bb8cc477-5bf0-4f89-9e22-7ef0c58125fe`).
pub const SHAMAN_IDENTITY_EXT_OID_BYTES: [u8; 20] = [
    0x69, 0x82, 0xf7, 0x8c, 0xe2, 0x9d, 0xeb, 0xbf, 0x82, 0xbe, 0x93, 0x9e, 0x91, 0x9f, 0xde, 0x8c,
    0xac, 0x84, 0xcb, 0x7e,
];

/// DER value octets of `id-at-commonName` (`2.5.4.3`).
const OID_COMMON_NAME: [u8; 3] = [0x55, 0x04, 0x03];

/// Canonical DER `Version` `[0] EXPLICIT INTEGER 2` (X.509 v3).
const VERSION_V3_DER: [u8; 5] = [0xa0, 0x03, 0x02, 0x01, 0x02];

/// Canonical DER positive `serialNumber = 1`.
const SERIAL_ONE_DER: [u8; 3] = [0x02, 0x01, 0x01];

/// Canonical DER `Validity`: `2025-01-01T00:00:00Z` (UTCTime per RFC 5280) to
/// `9999-12-31T23:59:59Z` (RFC 5280 Section 4.1.2.5 no well-defined expiration).
const VALIDITY_DER: [u8; 34] = [
    0x30, 0x20, // SEQUENCE (32)
    0x17, 0x0d, b'2', b'5', b'0', b'1', b'0', b'1', b'0', b'0', b'0', b'0', b'0', b'0', b'Z', 0x18,
    0x0f, b'9', b'9', b'9', b'9', b'1', b'2', b'3', b'1', b'2', b'3', b'5', b'9', b'5', b'9', b'Z',
];

/// Empty DER `Name` (`SEQUENCE {}`), used for non-enrolment client `subject`.
const EMPTY_NAME_DER: [u8; 2] = [0x30, 0x00];

/// Canonical DER `Name` carrying RFC 9925 §3.2 `id-rdna-unsigned`
/// (`1.3.6.1.5.5.7.25.1`) with an empty `UTF8String` (`0c 00`).
const UNSIGNED_ISSUER_NAME_DER: [u8; 18] = [
    0x30, 0x10, // Name SEQUENCE (16)
    0x31, 0x0e, // RDN SET (14)
    0x30, 0x0c, // AttributeTypeAndValue SEQUENCE (12)
    0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x19, 0x01, // OID 1.3.6.1.5.5.7.25.1
    0x0c, 0x00, // empty UTF8String
];

/// Endpoint role for leaf profile validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafRole {
    /// Serving Server leaf (must not carry an enrolment token CN).
    Server,
    /// Client leaf (empty subject for regular peer, or single `shaman-invite-` CN for enrolment).
    Client,
}

/// Validated contents of an RFC 9925 unsigned leaf certificate.
///
/// Redacts any enrolment token in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ParsedUnsignedLeaf {
    pub identity: CanonicalIdentity,
    pub enrollment_token: Option<InviteToken>,
}

impl fmt::Debug for ParsedUnsignedLeaf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedUnsignedLeaf")
            .field("identity", &self.identity)
            .field("has_enrollment_token", &self.enrollment_token.is_some())
            .finish()
    }
}

/// Why an RFC 9925 unsigned leaf certificate was rejected.
///
/// Separates unsupported future/legacy identities ([`Self::UnsupportedIdentity`])
/// from structurally damaged or malformed leaves so callers can preserve
/// unsupported-identity diagnostics without conflating them with invalid proofs.
/// Never embeds raw token bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafError {
    /// Leaf DER exceeds [`MAX_UNSIGNED_LEAF_DER_LEN`] (4096 bytes).
    TooLarge { actual: usize, max: usize },
    /// Peer presented a certificate chain instead of a single leaf.
    ChainNotAllowed { count: usize },
    /// DER wrapper, version, serial, validity, or trailing bytes are malformed.
    MalformedDer(&'static str),
    /// Certificate is not a compliant RFC 9925 unsigned leaf.
    NotUnsigned(&'static str),
    /// Missing, non-critical, duplicate, wrong-OID, or malformed Shaman extension.
    MissingOrInvalidExtension(&'static str),
    /// Subject or issuer violated the role's common-name rules.
    InvalidSubject(&'static str),
    /// Well-formed leaf carrying an unsupported format, strategy, algorithm, or combination.
    UnsupportedIdentity(DecodeError),
    /// Leaf SPKI or key material failed strict canonical validation.
    DamagedIdentity(DecodeError),
}

impl LeafError {
    /// Returns `true` when the leaf itself is structurally valid but declares
    /// an unsupported format, strategy, algorithm, or combination.
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::UnsupportedIdentity(_))
    }
}

impl fmt::Display for LeafError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { actual, max } => {
                write!(f, "unsigned leaf is too large ({actual} bytes; max {max})")
            }
            Self::ChainNotAllowed { count } => {
                write!(
                    f,
                    "certificate chains are not allowed (received {count} certificates)"
                )
            }
            Self::MalformedDer(detail) => write!(f, "malformed unsigned leaf DER: {detail}"),
            Self::NotUnsigned(detail) => {
                write!(f, "leaf is not an RFC 9925 unsigned certificate: {detail}")
            }
            Self::MissingOrInvalidExtension(detail) => {
                write!(f, "invalid Shaman identity extension: {detail}")
            }
            Self::InvalidSubject(detail) => write!(f, "invalid leaf subject: {detail}"),
            Self::UnsupportedIdentity(err) => write!(f, "unsupported identity in leaf: {err}"),
            Self::DamagedIdentity(err) => write!(f, "damaged identity in leaf: {err}"),
        }
    }
}

impl std::error::Error for LeafError {}

/// Builds a canonical RFC 9925 unsigned leaf for a Serving Server.
pub fn build_server_leaf(identity: &CanonicalIdentity) -> CertificateDer<'static> {
    let name = encode_single_cn_name(SERVING_IDENTITY_NAME);
    build_raw_unsigned_leaf(
        identity.format(),
        identity.strategy().to_byte(),
        identity.spki_der(),
        &name,
        &name,
    )
}

/// Builds a canonical RFC 9925 unsigned leaf for a Peer client.
///
/// The `issuer` is always the RFC 9925 §3.2 `id-rdna-unsigned` placeholder RDN
/// (`1.3.6.1.5.5.7.25.1` with an empty `UTF8String`) so the leaf satisfies
/// RFC 5280's non-empty issuer requirement without duplicating any enrolment
/// token. When `enrollment_token` is `Some`, `subject` carries a single
/// `CommonName` `shaman-invite-<43 base64url chars>`; otherwise `subject` is
/// empty.
pub fn build_client_leaf(
    identity: &CanonicalIdentity,
    enrollment_token: Option<&InviteToken>,
) -> CertificateDer<'static> {
    let subject = match enrollment_token {
        Some(token) => {
            let cn = token.enrollment_common_name();
            encode_single_cn_name(cn.as_str())
        }
        None => EMPTY_NAME_DER.to_vec(),
    };
    build_raw_unsigned_leaf(
        identity.format(),
        identity.strategy().to_byte(),
        identity.spki_der(),
        &UNSIGNED_ISSUER_NAME_DER,
        &subject,
    )
}

/// Strictly validates a single RFC 9925 unsigned leaf certificate according to
/// Shaman's private profile and `role`, rejecting chains, oversize leaves,
/// self-signed leaves, non-canonical DER, and invalid or duplicate extensions.
pub fn parse_unsigned_leaf(
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    role: LeafRole,
) -> Result<ParsedUnsignedLeaf, LeafError> {
    if !intermediates.is_empty() {
        return Err(LeafError::ChainNotAllowed {
            count: intermediates.len() + 1,
        });
    }
    let der = end_entity.as_ref();
    if der.len() > MAX_UNSIGNED_LEAF_DER_LEN {
        return Err(LeafError::TooLarge {
            actual: der.len(),
            max: MAX_UNSIGNED_LEAF_DER_LEN,
        });
    }

    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let (cert_body, trailing) = read_der_tlv(der, 0x30)?;
    if !trailing.is_empty() {
        return Err(LeafError::MalformedDer("trailing bytes after Certificate"));
    }

    let (tbs_body, after_tbs) = read_der_tlv(cert_body, 0x30)?;
    let (outer_sig_alg_tlv, after_sig_alg) = read_der_tlv_raw(after_tbs, 0x30)?;
    if outer_sig_alg_tlv != ID_ALG_UNSIGNED_ALG_ID {
        return Err(LeafError::NotUnsigned(
            "outer signatureAlgorithm must be id-alg-unsigned with absent parameters",
        ));
    }
    let (sig_value_tlv, after_sig_val) = read_der_tlv_raw(after_sig_alg, 0x03)?;
    if !after_sig_val.is_empty() {
        return Err(LeafError::MalformedDer(
            "trailing bytes after signatureValue",
        ));
    }
    if sig_value_tlv != EMPTY_BIT_STRING {
        return Err(LeafError::NotUnsigned(
            "signatureValue must be an empty BIT STRING",
        ));
    }

    // TBSCertificate
    // 1. version [0] EXPLICIT INTEGER 2 (v3 required because extensions are present)
    let (version_tlv, rest) = read_der_tlv_raw(tbs_body, 0xa0)?;
    if version_tlv != VERSION_V3_DER {
        return Err(LeafError::MalformedDer("TBSCertificate version must be v3"));
    }

    // 2. serialNumber INTEGER (positive, 1..=20 bytes, canonical DER)
    let (serial_bytes, rest) = read_der_tlv(rest, 0x02)?;
    validate_positive_der_integer(serial_bytes)?;

    // 3. signature AlgorithmIdentifier (must be id-alg-unsigned, parameters absent)
    let (inner_sig_alg_tlv, rest) = read_der_tlv_raw(rest, 0x30)?;
    if inner_sig_alg_tlv != ID_ALG_UNSIGNED_ALG_ID {
        return Err(LeafError::NotUnsigned(
            "TBSCertificate.signature must be id-alg-unsigned with absent parameters",
        ));
    }

    // 4. issuer Name
    let (issuer_body, rest) = read_der_tlv(rest, 0x30)?;
    validate_issuer_name(issuer_body)?;

    // 5. validity Validity
    let (validity_body, rest) = read_der_tlv(rest, 0x30)?;
    validate_validity(validity_body)?;

    // 6. subject Name
    let (subject_body, rest) = read_der_tlv(rest, 0x30)?;
    let enrollment_token = parse_subject_name(subject_body, role)?;

    // 7. subjectPublicKeyInfo SubjectPublicKeyInfo (exact raw DER TLV)
    let (spki_der, rest) = read_der_tlv_raw(rest, 0x30)?;

    // 8. Reject optional issuerUniqueID [1] / subjectUniqueID [2]; require [3] EXPLICIT Extensions
    let Some(&next_tag) = rest.first() else {
        return Err(LeafError::MissingOrInvalidExtension(
            "missing extensions field",
        ));
    };
    if next_tag == 0x81 || next_tag == 0x82 {
        return Err(LeafError::MalformedDer(
            "issuerUniqueID and subjectUniqueID are not allowed",
        ));
    }
    if next_tag != 0xa3 {
        return Err(LeafError::MissingOrInvalidExtension(
            "expected [3] EXPLICIT extensions",
        ));
    }
    let (exts_explicit_body, after_exts) = read_der_tlv(rest, 0xa3)?;
    if !after_exts.is_empty() {
        return Err(LeafError::MalformedDer(
            "trailing bytes after TBSCertificate extensions",
        ));
    }

    let (format, strategy) = parse_single_shaman_extension(exts_explicit_body)?;

    let identity = CanonicalIdentity::from_parts(format, strategy, spki_der).map_err(|err| {
        if err.is_unsupported() {
            LeafError::UnsupportedIdentity(err)
        } else {
            LeafError::DamagedIdentity(err)
        }
    })?;

    Ok(ParsedUnsignedLeaf {
        identity,
        enrollment_token,
    })
}

/// Encodes an RFC 9925 unsigned leaf directly from raw components.
pub(crate) fn build_raw_unsigned_leaf(
    format: u8,
    strategy: u8,
    spki_der: &[u8],
    issuer_der: &[u8],
    subject_der: &[u8],
) -> CertificateDer<'static> {
    let ext_der = encode_shaman_extensions(format, strategy);

    let mut tbs_body = Vec::with_capacity(
        VERSION_V3_DER.len()
            + SERIAL_ONE_DER.len()
            + ID_ALG_UNSIGNED_ALG_ID.len()
            + issuer_der.len()
            + VALIDITY_DER.len()
            + subject_der.len()
            + spki_der.len()
            + ext_der.len(),
    );
    tbs_body.extend_from_slice(&VERSION_V3_DER);
    tbs_body.extend_from_slice(&SERIAL_ONE_DER);
    tbs_body.extend_from_slice(&ID_ALG_UNSIGNED_ALG_ID);
    tbs_body.extend_from_slice(issuer_der);
    tbs_body.extend_from_slice(&VALIDITY_DER);
    tbs_body.extend_from_slice(subject_der);
    tbs_body.extend_from_slice(spki_der);
    tbs_body.extend_from_slice(&ext_der);

    let tbs_der = wrap_der_tlv(0x30, &tbs_body);

    let mut cert_body =
        Vec::with_capacity(tbs_der.len() + ID_ALG_UNSIGNED_ALG_ID.len() + EMPTY_BIT_STRING.len());
    cert_body.extend_from_slice(&tbs_der);
    cert_body.extend_from_slice(&ID_ALG_UNSIGNED_ALG_ID);
    cert_body.extend_from_slice(&EMPTY_BIT_STRING);

    let cert_der = wrap_der_tlv(0x30, &cert_body);
    debug_assert!(cert_der.len() <= MAX_UNSIGNED_LEAF_DER_LEN);
    CertificateDer::from(cert_der)
}

fn encode_shaman_extensions(format: u8, strategy: u8) -> Vec<u8> {
    // extnID (OID), critical (BOOLEAN TRUE), extnValue (OCTET STRING wrapping 04 02 format strategy)
    let oid_tlv = wrap_der_tlv(0x06, &SHAMAN_IDENTITY_EXT_OID_BYTES);
    let critical_tlv: [u8; 3] = [0x01, 0x01, 0xff];
    let extn_value_tlv: [u8; 6] = [0x04, 0x04, 0x04, 0x02, format, strategy];

    let mut ext_body =
        Vec::with_capacity(oid_tlv.len() + critical_tlv.len() + extn_value_tlv.len());
    ext_body.extend_from_slice(&oid_tlv);
    ext_body.extend_from_slice(&critical_tlv);
    ext_body.extend_from_slice(&extn_value_tlv);

    let ext_seq = wrap_der_tlv(0x30, &ext_body);
    let exts_seq = wrap_der_tlv(0x30, &ext_seq);
    wrap_der_tlv(0xa3, &exts_seq)
}

pub(crate) fn encode_single_cn_name(cn: &str) -> Vec<u8> {
    let oid_tlv = wrap_der_tlv(0x06, &OID_COMMON_NAME);
    let value_tlv = wrap_der_tlv(0x0c, cn.as_bytes()); // UTF8String
    let mut atv_body = Vec::with_capacity(oid_tlv.len() + value_tlv.len());
    atv_body.extend_from_slice(&oid_tlv);
    atv_body.extend_from_slice(&value_tlv);
    let atv = wrap_der_tlv(0x30, &atv_body);
    let rdn = wrap_der_tlv(0x31, &atv);
    wrap_der_tlv(0x30, &rdn)
}

fn parse_single_shaman_extension(exts_explicit_body: &[u8]) -> Result<(u8, u8), LeafError> {
    let (exts_seq_body, trailing) = read_der_tlv(exts_explicit_body, 0x30)?;
    if !trailing.is_empty() {
        return Err(LeafError::MissingOrInvalidExtension(
            "trailing bytes inside [3] EXPLICIT extensions",
        ));
    }
    if exts_seq_body.is_empty() {
        return Err(LeafError::MissingOrInvalidExtension(
            "extensions SEQUENCE must not be empty",
        ));
    }

    let (ext_body, after_first_ext) = read_der_tlv(exts_seq_body, 0x30)?;
    if !after_first_ext.is_empty() {
        return Err(LeafError::MissingOrInvalidExtension(
            "leaf must carry exactly one extension",
        ));
    }

    // extnID OBJECT IDENTIFIER
    let (oid_bytes, rest) = read_der_tlv(ext_body, 0x06)?;
    if oid_bytes != SHAMAN_IDENTITY_EXT_OID_BYTES {
        return Err(LeafError::MissingOrInvalidExtension(
            "extension OID does not match Shaman identity extension",
        ));
    }

    // critical BOOLEAN (MUST be present and DER TRUE = 0xFF)
    let Some(&0x01) = rest.first() else {
        return Err(LeafError::MissingOrInvalidExtension(
            "Shaman identity extension must be marked critical",
        ));
    };
    let (crit_bytes, rest) = read_der_tlv(rest, 0x01)?;
    if crit_bytes != [0xff] {
        return Err(LeafError::MissingOrInvalidExtension(
            "Shaman identity extension critical flag must be DER TRUE (0xFF)",
        ));
    }

    // extnValue OCTET STRING containing DER OCTET STRING `04 02 <format> <strategy>`
    let (extn_value_bytes, after_val) = read_der_tlv(rest, 0x04)?;
    if !after_val.is_empty() {
        return Err(LeafError::MissingOrInvalidExtension(
            "trailing bytes in Extension SEQUENCE",
        ));
    }
    if extn_value_bytes.len() != 4 || extn_value_bytes[0] != 0x04 || extn_value_bytes[1] != 0x02 {
        return Err(LeafError::MissingOrInvalidExtension(
            "extnValue must contain exact DER OCTET STRING 04 02 <format> <strategy>",
        ));
    }

    Ok((extn_value_bytes[2], extn_value_bytes[3]))
}

fn validate_positive_der_integer(bytes: &[u8]) -> Result<(), LeafError> {
    if bytes.is_empty() || bytes.len() > 20 {
        return Err(LeafError::MalformedDer(
            "serialNumber must be 1..=20 DER bytes",
        ));
    }
    // Positive integer: sign bit must be 0, and value must not be 0.
    if (bytes[0] & 0x80) != 0 {
        return Err(LeafError::MalformedDer("serialNumber must be positive"));
    }
    if bytes.iter().all(|&b| b == 0) {
        return Err(LeafError::MalformedDer("serialNumber must be non-zero"));
    }
    // Canonical DER: a leading 0x00 byte is allowed ONLY when the next byte has MSB set.
    if bytes.len() > 1 && bytes[0] == 0x00 && (bytes[1] & 0x80) == 0 {
        return Err(LeafError::MalformedDer(
            "serialNumber is not minimal canonical DER",
        ));
    }
    Ok(())
}

fn validate_validity(validity_body: &[u8]) -> Result<(), LeafError> {
    let (not_before, rest) = read_der_time(validity_body)?;
    let (not_after, rest) = read_der_time(rest)?;
    if !rest.is_empty() {
        return Err(LeafError::MalformedDer("trailing bytes in Validity"));
    }
    if not_before > not_after {
        return Err(LeafError::MalformedDer(
            "Validity notBefore must not be after notAfter",
        ));
    }
    Ok(())
}

type CalendarTime = (u16, u8, u8, u8, u8, u8);

fn read_der_time(input: &[u8]) -> Result<(CalendarTime, &[u8]), LeafError> {
    let Some(&tag) = input.first() else {
        return Err(LeafError::MalformedDer("truncated Validity time"));
    };
    let (bytes, rest) = read_der_length_and_value(&input[1..])?;
    let (year, month, day, hour, minute, second) = match tag {
        // UTCTime: YYMMDDHHMMSSZ (13 ASCII bytes, RFC 5280 years 1950..=2049)
        0x17 => {
            if bytes.len() != 13 || bytes[12] != b'Z' || !bytes[..12].iter().all(u8::is_ascii_digit)
            {
                return Err(LeafError::MalformedDer("malformed UTCTime in Validity"));
            }
            let yy = parse_two_digits(&bytes[0..2]);
            let year = if yy >= 50 {
                1900 + u16::from(yy)
            } else {
                2000 + u16::from(yy)
            };
            (
                year,
                parse_two_digits(&bytes[2..4]),
                parse_two_digits(&bytes[4..6]),
                parse_two_digits(&bytes[6..8]),
                parse_two_digits(&bytes[8..10]),
                parse_two_digits(&bytes[10..12]),
            )
        }
        // GeneralizedTime: YYYYMMDDHHMMSSZ (15 ASCII bytes, RFC 5280 years >= 2050)
        0x18 => {
            if bytes.len() != 15 || bytes[14] != b'Z' || !bytes[..14].iter().all(u8::is_ascii_digit)
            {
                return Err(LeafError::MalformedDer(
                    "malformed GeneralizedTime in Validity",
                ));
            }
            let year = u16::from(parse_two_digits(&bytes[0..2])) * 100
                + u16::from(parse_two_digits(&bytes[2..4]));
            if year < 2050 {
                return Err(LeafError::MalformedDer(
                    "GeneralizedTime in Validity must represent year 2050 or later",
                ));
            }
            (
                year,
                parse_two_digits(&bytes[4..6]),
                parse_two_digits(&bytes[6..8]),
                parse_two_digits(&bytes[8..10]),
                parse_two_digits(&bytes[10..12]),
                parse_two_digits(&bytes[12..14]),
            )
        }
        _ => {
            return Err(LeafError::MalformedDer(
                "Validity field must be UTCTime or GeneralizedTime",
            ));
        }
    };
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(LeafError::MalformedDer("invalid calendar time in Validity"));
    }
    Ok(((year, month, day, hour, minute, second), rest))
}

fn parse_two_digits(bytes: &[u8]) -> u8 {
    (bytes[0] - b'0') * 10 + (bytes[1] - b'0')
}

const fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Validates an `issuer` `Name` is non-empty canonical DER (RFC 5280 §4.1.2.4 /
/// RFC 9925 §3.2) and carries no `shaman-invite-` token in any attribute or
/// ASN.1 string representation.
fn validate_issuer_name(mut body: &[u8]) -> Result<(), LeafError> {
    if body.is_empty() {
        return Err(LeafError::MalformedDer("issuer Name must not be empty"));
    }
    while !body.is_empty() {
        let (mut rdn_body, next_rdn) = read_der_tlv(body, 0x31)?;
        if rdn_body.is_empty() {
            return Err(LeafError::MalformedDer("empty RDN in issuer"));
        }
        while !rdn_body.is_empty() {
            let (atv_body, next_atv) = read_der_tlv(rdn_body, 0x30)?;
            let (oid, val_tlv) = read_der_tlv(atv_body, 0x06)?;
            validate_der_oid(oid)?;
            let (val_tag, val_bytes, trailing) = read_any_der_tlv(val_tlv)?;
            if !trailing.is_empty() {
                return Err(LeafError::MalformedDer(
                    "trailing bytes in issuer attribute",
                ));
            }
            validate_issuer_attr_value(val_tag, val_bytes)?;
            rdn_body = next_atv;
        }
        body = next_rdn;
    }
    Ok(())
}

fn validate_der_oid(oid: &[u8]) -> Result<(), LeafError> {
    if oid.is_empty() {
        return Err(LeafError::MalformedDer("empty OID in issuer attribute"));
    }
    let mut i = 0;
    while i < oid.len() {
        if oid[i] == 0x80 {
            return Err(LeafError::MalformedDer(
                "non-minimal base-128 OID arc in issuer attribute",
            ));
        }
        while (oid[i] & 0x80) != 0 {
            i += 1;
            if i >= oid.len() {
                return Err(LeafError::MalformedDer(
                    "truncated base-128 OID arc in issuer attribute",
                ));
            }
        }
        i += 1;
    }
    Ok(())
}

fn validate_issuer_attr_value(tag: u8, bytes: &[u8]) -> Result<(), LeafError> {
    match tag {
        // UTF8String
        0x0c => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| LeafError::MalformedDer("invalid UTF8String in issuer"))?;
            reject_issuer_token_smuggling(text)?;
        }
        // NumericString, PrintableString, IA5String, VisibleString (ASCII subsets)
        0x12 | 0x13 | 0x16 | 0x1a => {
            if !bytes.is_ascii() {
                return Err(LeafError::MalformedDer(
                    "non-ASCII bytes in issuer ASCII string",
                ));
            }
            let text = std::str::from_utf8(bytes).expect("ASCII is valid UTF-8");
            reject_issuer_token_smuggling(text)?;
        }
        // TeletexString / GeneralString
        0x14 | 0x1b => {
            reject_issuer_token_bytes(bytes)?;
        }
        // BMPString (UCS-2 / UTF-16BE)
        0x1e => {
            let (chunks, remainder) = bytes.as_chunks::<2>();
            if !remainder.is_empty() {
                return Err(LeafError::MalformedDer(
                    "odd byte length in issuer BMPString",
                ));
            }
            let units: Vec<u16> = chunks.iter().copied().map(u16::from_be_bytes).collect();
            let text = String::from_utf16(&units)
                .map_err(|_| LeafError::MalformedDer("invalid UTF-16BE in issuer BMPString"))?;
            reject_issuer_token_smuggling(&text)?;
        }
        // UniversalString (UTF-32BE)
        0x1c => {
            let (chunks, remainder) = bytes.as_chunks::<4>();
            if !remainder.is_empty() {
                return Err(LeafError::MalformedDer(
                    "invalid byte length in issuer UniversalString",
                ));
            }
            let mut text = String::with_capacity(chunks.len());
            for &chunk in chunks {
                let code = u32::from_be_bytes(chunk);
                let ch = char::from_u32(code).ok_or(LeafError::MalformedDer(
                    "invalid scalar in issuer UniversalString",
                ))?;
                text.push(ch);
            }
            reject_issuer_token_smuggling(&text)?;
        }
        // Any other ASN.1 value tag: still forbid raw enrolment prefix bytes.
        _ => {
            reject_issuer_token_bytes(bytes)?;
        }
    }
    Ok(())
}

fn reject_issuer_token_smuggling(text: &str) -> Result<(), LeafError> {
    reject_issuer_token_bytes(text.as_bytes())
}

fn reject_issuer_token_bytes(bytes: &[u8]) -> Result<(), LeafError> {
    let needle = ENROLLMENT_CN_PREFIX.as_bytes();
    if bytes
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
    {
        return Err(LeafError::InvalidSubject(
            "enrolment token must not appear in issuer",
        ));
    }
    Ok(())
}

/// Strictly parses the `subject` `Name` according to `role`.
fn parse_subject_name(
    subject_body: &[u8],
    role: LeafRole,
) -> Result<Option<InviteToken>, LeafError> {
    if subject_body.is_empty() {
        return Ok(None);
    }

    // At most one RDN containing a single CommonName attribute is permitted.
    let (rdn_body, after_rdn) = read_der_tlv(subject_body, 0x31)?;
    if !after_rdn.is_empty() {
        return Err(LeafError::InvalidSubject(
            "subject must contain at most one RDN",
        ));
    }
    let (atv_body, after_atv) = read_der_tlv(rdn_body, 0x30)?;
    if !after_atv.is_empty() {
        return Err(LeafError::InvalidSubject(
            "subject RDN must contain a single attribute",
        ));
    }
    let (oid, val_tlv) = read_der_tlv(atv_body, 0x06)?;
    if oid != OID_COMMON_NAME {
        return Err(LeafError::InvalidSubject(
            "subject attribute must be CommonName (2.5.4.3)",
        ));
    }
    let (val_tag, val_bytes, trailing) = read_any_der_tlv(val_tlv)?;
    if !trailing.is_empty() {
        return Err(LeafError::InvalidSubject(
            "trailing bytes in subject CommonName attribute",
        ));
    }

    match role {
        LeafRole::Client => {
            // Base64url contains `_`, which is only valid in UTF8String (0x0C).
            if val_tag != 0x0c {
                return Err(LeafError::InvalidSubject(
                    "enrolment client CommonName must be UTF8String",
                ));
            }
            let cn = std::str::from_utf8(val_bytes)
                .map_err(|_| LeafError::InvalidSubject("CommonName is not valid UTF-8"))?;
            let token = InviteToken::from_enrollment_common_name(cn).map_err(|_| {
                LeafError::InvalidSubject(
                    "client CommonName must be canonical shaman-invite-<43 base64url>",
                )
            })?;
            Ok(Some(token))
        }
        LeafRole::Server => {
            if !matches!(val_tag, 0x0c | 0x13) {
                return Err(LeafError::InvalidSubject(
                    "server CommonName must be UTF8String or PrintableString",
                ));
            }
            let cn = std::str::from_utf8(val_bytes)
                .map_err(|_| LeafError::InvalidSubject("server CommonName is not valid UTF-8"))?;
            if cn.starts_with(ENROLLMENT_CN_PREFIX) {
                return Err(LeafError::InvalidSubject(
                    "server leaf must not carry an enrolment token CommonName",
                ));
            }
            Ok(None)
        }
    }
}

pub(crate) fn wrap_der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let len = value.len();
    let header_len = if len < 0x80 {
        2
    } else if len <= 0xff {
        3
    } else {
        4
    };
    let mut out = Vec::with_capacity(header_len + len);
    out.push(tag);
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else {
        assert!(len <= u16::MAX as usize, "DER TLV exceeds u16 length");
        out.push(0x82);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    }
    out.extend_from_slice(value);
    out
}

fn read_der_tlv(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), LeafError> {
    let Some(&tag) = input.first() else {
        return Err(LeafError::MalformedDer("unexpected end of DER input"));
    };
    if tag != expected_tag {
        return Err(LeafError::MalformedDer("unexpected DER tag"));
    }
    read_der_length_and_value(&input[1..])
}

fn read_der_tlv_raw(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), LeafError> {
    let (_, rest) = read_der_tlv(input, expected_tag)?;
    let consumed = input.len() - rest.len();
    Ok((&input[..consumed], rest))
}

fn read_any_der_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8]), LeafError> {
    let Some(&tag) = input.first() else {
        return Err(LeafError::MalformedDer("unexpected end of DER input"));
    };
    if (tag & 0x1f) == 0x1f {
        return Err(LeafError::MalformedDer("high-tag-number DER not supported"));
    }
    let (val, rest) = read_der_length_and_value(&input[1..])?;
    Ok((tag, val, rest))
}

fn read_der_length_and_value(input: &[u8]) -> Result<(&[u8], &[u8]), LeafError> {
    let Some(&first) = input.first() else {
        return Err(LeafError::MalformedDer("truncated DER length"));
    };
    let (len, rest) = if (first & 0x80) == 0 {
        (usize::from(first), &input[1..])
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 2 {
            return Err(LeafError::MalformedDer(
                "indefinite or oversize DER length encoding",
            ));
        }
        if input.len() < 1 + count {
            return Err(LeafError::MalformedDer("truncated long-form DER length"));
        }
        let len_bytes = &input[1..1 + count];
        if len_bytes[0] == 0x00 {
            return Err(LeafError::MalformedDer("non-canonical DER length"));
        }
        let len = match count {
            1 => usize::from(len_bytes[0]),
            2 => usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]])),
            _ => unreachable!(),
        };
        if len < 0x80 || (count == 2 && len <= 0xff) {
            return Err(LeafError::MalformedDer("non-minimal DER length"));
        }
        (len, &input[1 + count..])
    };
    if rest.len() < len {
        return Err(LeafError::MalformedDer("DER value truncated"));
    }
    Ok(rest.split_at(len))
}

/// Test-only helpers to construct custom and intentionally malformed unsigned
/// leaves for boundary, unsupported-identity, and adversarial testing.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use super::*;

    /// Builds an unsigned leaf with arbitrary `(format, strategy, spki_der)`
    /// and optional subject CommonName, bypassing canonical identity checks so
    /// tests can exercise unknown formats, strategies, algorithms, and
    /// declaration substitution.
    pub fn custom_unsigned_leaf(
        format: u8,
        strategy: u8,
        spki_der: &[u8],
        subject_cn: Option<&str>,
    ) -> CertificateDer<'static> {
        let subject = match subject_cn {
            Some(cn) => encode_single_cn_name(cn),
            None => EMPTY_NAME_DER.to_vec(),
        };
        build_raw_unsigned_leaf(
            format,
            strategy,
            spki_der,
            &UNSIGNED_ISSUER_NAME_DER,
            &subject,
        )
    }

    /// Builds a leaf with custom `validity_der` (raw `Validity` SEQUENCE TLV)
    /// to test calendar date and `notBefore <= notAfter` validation.
    pub fn raw_leaf_with_validity(
        format: u8,
        strategy: u8,
        spki_der: &[u8],
        validity_der: &[u8],
    ) -> CertificateDer<'static> {
        let ext_der = encode_shaman_extensions(format, strategy);
        let mut tbs_body = Vec::new();
        tbs_body.extend_from_slice(&VERSION_V3_DER);
        tbs_body.extend_from_slice(&SERIAL_ONE_DER);
        tbs_body.extend_from_slice(&ID_ALG_UNSIGNED_ALG_ID);
        tbs_body.extend_from_slice(&UNSIGNED_ISSUER_NAME_DER);
        tbs_body.extend_from_slice(validity_der);
        tbs_body.extend_from_slice(&EMPTY_NAME_DER);
        tbs_body.extend_from_slice(spki_der);
        tbs_body.extend_from_slice(&ext_der);
        let tbs_der = wrap_der_tlv(0x30, &tbs_body);
        let mut cert_body = Vec::new();
        cert_body.extend_from_slice(&tbs_der);
        cert_body.extend_from_slice(&ID_ALG_UNSIGNED_ALG_ID);
        cert_body.extend_from_slice(&EMPTY_BIT_STRING);
        CertificateDer::from(wrap_der_tlv(0x30, &cert_body))
    }

    /// Builds a leaf with completely custom `extensions` raw DER bytes (or `None`
    /// to omit `[3] EXPLICIT extensions` entirely) and custom outer signature
    /// algorithm / value for testing RFC 9925 and extension profile enforcement.
    pub fn raw_leaf_with_parts(
        spki_der: &[u8],
        issuer_der: &[u8],
        subject_der: &[u8],
        inner_sig_alg: &[u8],
        outer_sig_alg: &[u8],
        signature_value: &[u8],
        extensions_der: Option<&[u8]>,
    ) -> CertificateDer<'static> {
        let mut tbs_body = Vec::new();
        tbs_body.extend_from_slice(&VERSION_V3_DER);
        tbs_body.extend_from_slice(&SERIAL_ONE_DER);
        tbs_body.extend_from_slice(inner_sig_alg);
        tbs_body.extend_from_slice(issuer_der);
        tbs_body.extend_from_slice(&VALIDITY_DER);
        tbs_body.extend_from_slice(subject_der);
        tbs_body.extend_from_slice(spki_der);
        if let Some(ext) = extensions_der {
            tbs_body.extend_from_slice(ext);
        }
        let tbs_der = wrap_der_tlv(0x30, &tbs_body);
        let mut cert_body = Vec::new();
        cert_body.extend_from_slice(&tbs_der);
        cert_body.extend_from_slice(outer_sig_alg);
        cert_body.extend_from_slice(signature_value);
        CertificateDer::from(wrap_der_tlv(0x30, &cert_body))
    }

    /// Encodes a single extension TLV with custom OID bytes, optional `critical`
    /// flag (`None` = omit), and raw `extnValue` content bytes.
    pub fn raw_extension_tlv(
        oid_bytes: &[u8],
        critical: Option<&[u8]>,
        extn_value_contents: &[u8],
    ) -> Vec<u8> {
        let mut body = wrap_der_tlv(0x06, oid_bytes);
        if let Some(crit) = critical {
            body.extend_from_slice(crit);
        }
        body.extend_from_slice(&wrap_der_tlv(0x04, extn_value_contents));
        wrap_der_tlv(0x30, &body)
    }

    /// Wraps one or more raw `Extension` TLVs into `[3] EXPLICIT Extensions`.
    pub fn wrap_extensions_field(extensions: &[&[u8]]) -> Vec<u8> {
        let mut seq_body = Vec::new();
        for ext in extensions {
            seq_body.extend_from_slice(ext);
        }
        let seq = wrap_der_tlv(0x30, &seq_body);
        wrap_der_tlv(0xa3, &seq)
    }

    /// Re-exports `ID_ALG_UNSIGNED_ALG_ID` for negative tests.
    pub const UNSIGNED_ALG_ID: [u8; 12] = ID_ALG_UNSIGNED_ALG_ID;
    /// Re-exports `EMPTY_BIT_STRING` for negative tests.
    pub const EMPTY_SIG_BIT_STRING: [u8; 3] = EMPTY_BIT_STRING;
    /// Re-exports `EMPTY_NAME_DER` for negative tests.
    pub const EMPTY_NAME: [u8; 2] = EMPTY_NAME_DER;
    /// Re-exports RFC 9925 §3.2 `UNSIGNED_ISSUER_NAME_DER` for negative tests.
    pub const UNSIGNED_ISSUER_NAME: [u8; 18] = UNSIGNED_ISSUER_NAME_DER;
    /// Encodes a single-attribute DER `Name` with arbitrary OID, string tag, and value bytes.
    pub fn single_attr_name(oid_bytes: &[u8], value_tag: u8, value_bytes: &[u8]) -> Vec<u8> {
        let oid_tlv = wrap_der_tlv(0x06, oid_bytes);
        let val_tlv = wrap_der_tlv(value_tag, value_bytes);
        let mut atv_body = Vec::with_capacity(oid_tlv.len() + val_tlv.len());
        atv_body.extend_from_slice(&oid_tlv);
        atv_body.extend_from_slice(&val_tlv);
        let atv = wrap_der_tlv(0x30, &atv_body);
        let rdn = wrap_der_tlv(0x31, &atv);
        wrap_der_tlv(0x30, &rdn)
    }
    /// Encodes a DER `Validity` SEQUENCE from two `(tag, bytes)` pairs.
    pub fn validity_tlv(
        not_before_tag: u8,
        not_before: &[u8],
        not_after_tag: u8,
        not_after: &[u8],
    ) -> Vec<u8> {
        let mut body = wrap_der_tlv(not_before_tag, not_before);
        body.extend_from_slice(&wrap_der_tlv(not_after_tag, not_after));
        wrap_der_tlv(0x30, &body)
    }
}
