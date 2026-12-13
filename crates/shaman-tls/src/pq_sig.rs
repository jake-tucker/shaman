//! Post-quantum TLS 1.3 signature verification algorithms for Shaman's pairing
//! `CryptoProvider`, backed by [`shaman_identity`] (ADR-0115).
//!
//! Covers the three TLS 1.3 signature schemes accepted by every Shaman endpoint:
//! - `0x0906` (`ML_DSA_87`, RFC 9881 pure ML-DSA-87 with empty context)
//! - `0x0905` (`ML_DSA_65`, RFC 9881 pure ML-DSA-65 with empty context)
//! - `0xFE45` (Shaman private-use RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512`)
//!
//! Standalone classical schemes (P-256, P-384, RSA, Ed25519) are deliberately
//! absent from [`PQ_SIG_ALGS`] and [`PQ_SIGNATURE_SCHEMES`].

use rustls::{
    SignatureScheme,
    crypto::WebPkiSupportedAlgorithms,
    pki_types::{AlgorithmIdentifier, InvalidSignature, SignatureVerificationAlgorithm},
};
use shaman_identity::{
    COMPOSITE_PUBLIC_KEY_LEN, CanonicalIdentity, ML_DSA_65_PUBLIC_KEY_LEN,
    ML_DSA_87_PUBLIC_KEY_LEN, P256PublicKey, TlsSignatureScheme,
};

/// Shaman private-use TLS 1.3 `SignatureScheme` for RFC 10073
/// `id-MLDSA65-ECDSA-P256-SHA512` (`0xFE45`).
pub const SHAMAN_COMPOSITE_TLS_SCHEME: SignatureScheme =
    SignatureScheme::Unknown(TlsSignatureScheme::ShamanCompositeMlDsa65EcdsaP256Sha512.to_u16());

/// All TLS 1.3 signature schemes offered and verified by every Shaman pairing
/// endpoint, in preference order.
pub const PQ_SIGNATURE_SCHEMES: [SignatureScheme; 3] = [
    SignatureScheme::ML_DSA_87,
    SignatureScheme::ML_DSA_65,
    SHAMAN_COMPOSITE_TLS_SCHEME,
];

/// Converts a canonical [`TlsSignatureScheme`] to its `rustls` [`SignatureScheme`].
pub const fn rustls_signature_scheme(scheme: TlsSignatureScheme) -> SignatureScheme {
    match scheme {
        TlsSignatureScheme::MlDsa87 => SignatureScheme::ML_DSA_87,
        TlsSignatureScheme::MlDsa65 => SignatureScheme::ML_DSA_65,
        TlsSignatureScheme::ShamanCompositeMlDsa65EcdsaP256Sha512 => SHAMAN_COMPOSITE_TLS_SCHEME,
    }
}

/// DER `AlgorithmIdentifier` body (OID with absent parameters) for RFC 9881
/// `id-ml-dsa-87` (`2.16.840.1.101.3.4.3.19`).
const ALG_ID_ML_DSA_87: AlgorithmIdentifier = AlgorithmIdentifier::from_slice(&[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13,
]);

/// DER `AlgorithmIdentifier` body (OID with absent parameters) for RFC 9881
/// `id-ml-dsa-65` (`2.16.840.1.101.3.4.3.18`).
const ALG_ID_ML_DSA_65: AlgorithmIdentifier = AlgorithmIdentifier::from_slice(&[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12,
]);

/// DER `AlgorithmIdentifier` body (OID with absent parameters) for RFC 10073
/// `id-MLDSA65-ECDSA-P256-SHA512` (`1.3.6.1.5.5.7.6.45`).
const ALG_ID_COMPOSITE: AlgorithmIdentifier =
    AlgorithmIdentifier::from_slice(&[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x06, 0x2d]);

#[derive(Debug)]
struct MlDsa87VerifyAlg;

impl SignatureVerificationAlgorithm for MlDsa87VerifyAlg {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        ALG_ID_ML_DSA_87
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        ALG_ID_ML_DSA_87
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        let key: &[u8; ML_DSA_87_PUBLIC_KEY_LEN] =
            public_key.try_into().map_err(|_| InvalidSignature)?;
        CanonicalIdentity::software_ml_dsa_87(key)
            .verify(message, signature)
            .map_err(|_| InvalidSignature)
    }
}

#[derive(Debug)]
struct MlDsa65VerifyAlg;

impl SignatureVerificationAlgorithm for MlDsa65VerifyAlg {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        ALG_ID_ML_DSA_65
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        ALG_ID_ML_DSA_65
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        let key: &[u8; ML_DSA_65_PUBLIC_KEY_LEN] =
            public_key.try_into().map_err(|_| InvalidSignature)?;
        CanonicalIdentity::hardware_ml_dsa_65(key)
            .verify(message, signature)
            .map_err(|_| InvalidSignature)
    }
}

#[derive(Debug)]
struct CompositeMlDsa65EcdsaP256VerifyAlg;

impl SignatureVerificationAlgorithm for CompositeMlDsa65EcdsaP256VerifyAlg {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        ALG_ID_COMPOSITE
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        ALG_ID_COMPOSITE
    }

    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        if public_key.len() != COMPOSITE_PUBLIC_KEY_LEN {
            return Err(InvalidSignature);
        }
        let (ml_dsa_bytes, p256_bytes) = public_key.split_at(ML_DSA_65_PUBLIC_KEY_LEN);
        let ml_dsa_key: &[u8; ML_DSA_65_PUBLIC_KEY_LEN] =
            ml_dsa_bytes.try_into().map_err(|_| InvalidSignature)?;
        let p256_key =
            P256PublicKey::from_uncompressed(p256_bytes).map_err(|_| InvalidSignature)?;
        CanonicalIdentity::hybrid(ml_dsa_key, p256_key)
            .verify(message, signature)
            .map_err(|_| InvalidSignature)
    }
}

static ML_DSA_87_ALG: &dyn SignatureVerificationAlgorithm = &MlDsa87VerifyAlg;
static ML_DSA_65_ALG: &dyn SignatureVerificationAlgorithm = &MlDsa65VerifyAlg;
static COMPOSITE_ALG: &dyn SignatureVerificationAlgorithm = &CompositeMlDsa65EcdsaP256VerifyAlg;

/// Post-quantum-only signature verification algorithms for Shaman pairing
/// connections (no standalone P-256, P-384, RSA, or Ed25519).
pub(crate) const PQ_SIG_ALGS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[ML_DSA_87_ALG, ML_DSA_65_ALG, COMPOSITE_ALG],
    mapping: &[
        (SignatureScheme::ML_DSA_87, &[ML_DSA_87_ALG]),
        (SignatureScheme::ML_DSA_65, &[ML_DSA_65_ALG]),
        (SHAMAN_COMPOSITE_TLS_SCHEME, &[COMPOSITE_ALG]),
    ],
};
