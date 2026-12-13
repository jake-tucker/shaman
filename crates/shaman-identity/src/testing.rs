//! Test-only fixtures covering all four canonical identity rows.
//!
//! Available under `#[cfg(test)]` and the `test-support` Cargo feature so
//! downstream crates (`shaman-pairing`, `shaman-relay-protocol`,
//! `shaman-thin-client`, `shaman-relay`, and `shaman`) can exercise all four
//! rows and all 16 ordered pairs deterministically on every platform without
//! physical hardware.

use std::sync::Arc;

use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use zeroize::Zeroize;

use crate::{
    codec::{CanonicalIdentity, IdentityKind},
    p256::{P256PublicKey, derive_deterministic_p256_keypair},
    signer::{
        CallbackSigner, CompositeSigner, IdentitySigner, ML_DSA_SEED_LEN, SignError,
        SoftwareMlDsa65Signer, SoftwareMlDsa87Signer, generate_ml_dsa_seed,
    },
};

/// Creates a fresh OS-random [`IdentitySigner`] for `kind`.
pub fn fresh_signer(kind: IdentityKind) -> IdentitySigner {
    match kind {
        IdentityKind::HardwareMlDsa87 => {
            let (software, _seed) = SoftwareMlDsa87Signer::generate().expect("generate ML-DSA-87");
            hardware_ml_dsa_87_from_software(software)
        }
        IdentityKind::HardwareMlDsa65 => {
            let (software, _seed) = SoftwareMlDsa65Signer::generate().expect("generate ML-DSA-65");
            hardware_ml_dsa_65_from_software(software)
        }
        IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
            let (mldsa65, _seed) = SoftwareMlDsa65Signer::generate().expect("generate ML-DSA-65");
            let rng = SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
                .expect("generate P-256");
            let p256_key = Arc::new(
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("load generated P-256"),
            );
            let p256_pub = P256PublicKey::from_uncompressed(p256_key.public_key().as_ref())
                .expect("generated P-256 point is valid");
            IdentitySigner::new(CompositeSigner::new(mldsa65, p256_pub, move |m_prime| {
                let rng = SystemRandom::new();
                p256_key
                    .sign(&rng, m_prime)
                    .map(|sig| sig.as_ref().to_vec())
                    .map_err(|_| SignError::permanent("test P-256 signing failed"))
            }))
        }
        IdentityKind::SoftwareMlDsa87 => {
            let (software, _seed) = SoftwareMlDsa87Signer::generate().expect("generate ML-DSA-87");
            IdentitySigner::new(software)
        }
    }
}

/// Creates a deterministic [`IdentitySigner`] for `kind` derived from `seed`.
///
/// The same `(kind, seed)` produces the exact same canonical identity and
/// fingerprint on macOS, Linux, Windows, and iOS.
pub fn deterministic_signer(kind: IdentityKind, seed: [u8; ML_DSA_SEED_LEN]) -> IdentitySigner {
    match kind {
        IdentityKind::HardwareMlDsa87 => {
            let derived = blake3::derive_key("Shaman test fixture hardware ML-DSA-87 v1", &seed);
            hardware_ml_dsa_87_from_raw_seed(derived)
        }
        IdentityKind::HardwareMlDsa65 => {
            let derived = blake3::derive_key("Shaman test fixture hardware ML-DSA-65 v1", &seed);
            hardware_ml_dsa_65_from_raw_seed(derived)
        }
        IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
            let mldsa_seed = blake3::derive_key("Shaman test fixture hybrid ML-DSA-65 v1", &seed);
            let p256_seed = blake3::derive_key("Shaman test fixture hybrid P-256 v1", &seed);
            let mldsa65 = SoftwareMlDsa65Signer::from_seed(&mldsa_seed);
            let (mut scalar, p256_pub) = derive_deterministic_p256_keypair(p256_seed);
            let rng = SystemRandom::new();
            let p256_key = Arc::new(
                EcdsaKeyPair::from_private_key_and_public_key(
                    &ECDSA_P256_SHA256_ASN1_SIGNING,
                    &scalar,
                    p256_pub.as_uncompressed(),
                    &rng,
                )
                .expect("build deterministic ring P-256 key"),
            );
            scalar.zeroize();
            IdentitySigner::new(CompositeSigner::new(mldsa65, p256_pub, move |m_prime| {
                let rng = SystemRandom::new();
                p256_key
                    .sign(&rng, m_prime)
                    .map(|sig| sig.as_ref().to_vec())
                    .map_err(|_| SignError::permanent("test P-256 signing failed"))
            }))
        }
        IdentityKind::SoftwareMlDsa87 => {
            let derived = blake3::derive_key("Shaman test fixture software ML-DSA-87 v1", &seed);
            software_ml_dsa_87_from_raw_seed(derived)
        }
    }
}

/// Builds a `01 hardware` ML-DSA-87 test signer directly from an exact FIPS 204 seed.
pub fn hardware_ml_dsa_87_from_raw_seed(seed: [u8; ML_DSA_SEED_LEN]) -> IdentitySigner {
    hardware_ml_dsa_87_from_software(SoftwareMlDsa87Signer::from_seed(&seed))
}

/// Builds a `01 hardware` ML-DSA-65 test signer directly from an exact FIPS 204 seed.
pub fn hardware_ml_dsa_65_from_raw_seed(seed: [u8; ML_DSA_SEED_LEN]) -> IdentitySigner {
    hardware_ml_dsa_65_from_software(SoftwareMlDsa65Signer::from_seed(&seed))
}

/// Builds a `03 software` ML-DSA-87 test signer directly from an exact FIPS 204 seed.
pub fn software_ml_dsa_87_from_raw_seed(seed: [u8; ML_DSA_SEED_LEN]) -> IdentitySigner {
    IdentitySigner::new(SoftwareMlDsa87Signer::from_seed(&seed))
}

/// Builds a pair of `(hardware_87, software_87)` signers sharing the exact same
/// underlying ML-DSA-87 keypair and SPKI, differing only in their strategy byte.
pub fn reused_ml_dsa_87_pair(seed: [u8; ML_DSA_SEED_LEN]) -> (IdentitySigner, IdentitySigner) {
    (
        hardware_ml_dsa_87_from_raw_seed(seed),
        software_ml_dsa_87_from_raw_seed(seed),
    )
}

/// Creates fresh signers for all four canonical identity rows in preference order.
pub fn all_fresh_signers() -> [IdentitySigner; 4] {
    IdentityKind::ALL.map(fresh_signer)
}

/// Creates deterministic signers for all four canonical identity rows from one `seed`.
pub fn all_deterministic_signers(seed: [u8; ML_DSA_SEED_LEN]) -> [IdentitySigner; 4] {
    IdentityKind::ALL.map(|kind| deterministic_signer(kind, seed))
}

/// Draws a fresh random 32-byte seed for test fixtures.
pub fn fresh_seed() -> [u8; ML_DSA_SEED_LEN] {
    *generate_ml_dsa_seed().expect("generate random test seed")
}

fn hardware_ml_dsa_87_from_software(software: SoftwareMlDsa87Signer) -> IdentitySigner {
    let identity = CanonicalIdentity::hardware_ml_dsa_87(software.public_key_bytes());
    let software = Arc::new(software);
    IdentitySigner::new(CallbackSigner::new(identity, move |message| {
        software.sign_pure(message).map(|sig| sig.to_vec())
    }))
}

fn hardware_ml_dsa_65_from_software(software: SoftwareMlDsa65Signer) -> IdentitySigner {
    let identity = CanonicalIdentity::hardware_ml_dsa_65(software.public_key_bytes());
    let software = Arc::new(software);
    IdentitySigner::new(CallbackSigner::new(identity, move |message| {
        software.sign_pure(message).map(|sig| sig.to_vec())
    }))
}
