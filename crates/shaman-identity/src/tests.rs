//! Independent RFC 9881 / RFC 10073 vector cross-checks, independent library
//! cross-checks (`ml-dsa`, `p256`, `sha2`, `x509-parser`), and exhaustive
//! mutation / stripping / alternate-encoding tests for `shaman-identity`.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ml_dsa::{
    B32, KeyInit as _, Keypair as _, MlDsa65, MlDsa87, Signature as RustCryptoMlDsaSig,
    SigningKey as RustCryptoMlDsaSk, VerifyingKey as RustCryptoMlDsaVk,
    pkcs8::EncodePublicKey as _,
    signature::{Signer as _, Verifier as _},
};
use p256::{
    PublicKey as RustCryptoP256PublicKey, SecretKey as RustCryptoP256SecretKey,
    ecdsa::{
        DerSignature as RustCryptoEcdsaDerSig, SigningKey as RustCryptoP256SigningKey,
        VerifyingKey as RustCryptoP256VerifyingKey,
        signature::{Signer as _, Verifier as _},
    },
    pkcs8::EncodePublicKey as _,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha512};
use x509_parser::prelude::{FromDer as _, X509Certificate};

use crate::{
    AuthError, COMPOSITE_CANONICAL_LEN, COMPOSITE_LABEL, COMPOSITE_PREFIX,
    COMPOSITE_SIGNATURE_MAX_LEN, COMPOSITE_SIGNATURE_MIN_LEN, COMPOSITE_SPKI_LEN, CallbackSigner,
    CanonicalIdentity, CompositeSigner, DamageReason, DecodeError, FINGERPRINT_CONTEXT, FORMAT_V1,
    Fingerprint, FingerprintError, IdentityAlgorithm, IdentityKind, IdentitySigner,
    IdentityStrategy, ML_DSA_65_CANONICAL_LEN, ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_65_SIGNATURE_LEN,
    ML_DSA_65_SPKI_LEN, ML_DSA_87_CANONICAL_LEN, ML_DSA_87_SIGNATURE_LEN, ML_DSA_87_SPKI_LEN,
    P256PointError, P256PublicKey, PublicKeyMaterial, SelfCheckError, SignError,
    SoftwareMlDsa65Signer, SoftwareMlDsa87Signer, TlsSignatureScheme, VerifyError,
    composite_message_representative, encode_composite_spki, encode_ml_dsa_65_spki,
    encode_ml_dsa_87_spki, testing, verify_canonical_identity,
};

#[derive(Deserialize)]
struct RfcFixtures {
    rfc9881: Rfc9881Fixtures,
    rfc10073: Rfc10073Fixture,
}

#[derive(Deserialize)]
struct Rfc9881Fixtures {
    seed_hex: String,
    mldsa65_spki_b64: String,
    mldsa87_spki_b64: String,
    mldsa65_cert_b64: String,
    mldsa87_cert_b64: String,
}

#[derive(Deserialize)]
struct Rfc10073Fixture {
    #[serde(rename = "tcId")]
    tc_id: String,
    m_b64: String,
    pk_b64: String,
    x5c_b64: String,
    sk_b64: String,
    s_b64: String,
    s_with_context_b64: String,
}

fn load_fixtures() -> RfcFixtures {
    let raw = include_str!("../tests/fixtures/rfc_vectors.json");
    serde_json::from_str(raw).expect("parse RFC fixture JSON")
}

fn decode_hex_32(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64);
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex byte");
    }
    out
}

fn decode_b64(input: &str) -> Vec<u8> {
    BASE64.decode(input).expect("valid base64 fixture")
}

#[test]
fn rfc9881_mldsa65_and_mldsa87_vectors_and_certificates_match_byte_for_byte() {
    let fixtures = load_fixtures();
    let seed = decode_hex_32(&fixtures.rfc9881.seed_hex);

    // ML-DSA-65: seed -> SPKI matches RFC 9881 vector and RustCrypto `ml-dsa`.
    let expected_65_spki = decode_b64(&fixtures.rfc9881.mldsa65_spki_b64);
    let sw65 = SoftwareMlDsa65Signer::from_seed(&seed);
    let encoded_65_spki = encode_ml_dsa_65_spki(sw65.public_key_bytes());
    assert_eq!(encoded_65_spki, expected_65_spki);
    assert_eq!(encoded_65_spki.len(), ML_DSA_65_SPKI_LEN);

    let rc65_sk = RustCryptoMlDsaSk::<MlDsa65>::new(&B32::from(seed));
    let rc65_spki = rc65_sk
        .verifying_key()
        .to_public_key_der()
        .expect("RustCrypto ML-DSA-65 SPKI");
    assert_eq!(encoded_65_spki.as_slice(), rc65_spki.as_bytes());

    // Parse RFC 9881 ML-DSA-65 certificate and verify its self-signature.
    let cert65_der = decode_b64(&fixtures.rfc9881.mldsa65_cert_b64);
    let (rest, cert65) = X509Certificate::from_der(&cert65_der).expect("parse RFC 9881 65 cert");
    assert!(rest.is_empty());
    assert_eq!(cert65.public_key().raw, expected_65_spki.as_slice());

    let id65 = CanonicalIdentity::from_parts(
        FORMAT_V1,
        IdentityStrategy::Hardware.to_byte(),
        cert65.public_key().raw,
    )
    .expect("decode RFC 9881 ML-DSA-65 canonical identity");
    assert_eq!(id65.kind(), IdentityKind::HardwareMlDsa65);
    assert_eq!(id65.tls_scheme(), TlsSignatureScheme::MlDsa65);
    assert_eq!(id65.as_bytes().len(), ML_DSA_65_CANONICAL_LEN);
    assert_eq!(
        id65.verify(
            cert65.tbs_certificate.as_ref(),
            &cert65.signature_value.data
        ),
        Ok(())
    );
    assert_eq!(
        id65.verify_with_tls_scheme(
            0x0905,
            cert65.tbs_certificate.as_ref(),
            &cert65.signature_value.data,
        ),
        Ok(())
    );

    // ML-DSA-87: seed -> SPKI matches RFC 9881 vector and RustCrypto `ml-dsa`.
    let expected_87_spki = decode_b64(&fixtures.rfc9881.mldsa87_spki_b64);
    let sw87 = SoftwareMlDsa87Signer::from_seed(&seed);
    let encoded_87_spki = encode_ml_dsa_87_spki(sw87.public_key_bytes());
    assert_eq!(encoded_87_spki, expected_87_spki);
    assert_eq!(encoded_87_spki.len(), ML_DSA_87_SPKI_LEN);

    let rc87_sk = RustCryptoMlDsaSk::<MlDsa87>::new(&B32::from(seed));
    let rc87_spki = rc87_sk
        .verifying_key()
        .to_public_key_der()
        .expect("RustCrypto ML-DSA-87 SPKI");
    assert_eq!(encoded_87_spki.as_slice(), rc87_spki.as_bytes());

    // Parse RFC 9881 ML-DSA-87 certificate and verify under both 01 hardware and 03 software.
    let cert87_der = decode_b64(&fixtures.rfc9881.mldsa87_cert_b64);
    let (rest, cert87) = X509Certificate::from_der(&cert87_der).expect("parse RFC 9881 87 cert");
    assert!(rest.is_empty());
    assert_eq!(cert87.public_key().raw, expected_87_spki.as_slice());

    let hw87 = CanonicalIdentity::from_parts(
        FORMAT_V1,
        IdentityStrategy::Hardware.to_byte(),
        cert87.public_key().raw,
    )
    .expect("decode hardware 87");
    let sw87_id = CanonicalIdentity::from_parts(
        FORMAT_V1,
        IdentityStrategy::Software.to_byte(),
        cert87.public_key().raw,
    )
    .expect("decode software 87");

    assert_eq!(hw87.spki_der(), sw87_id.spki_der());
    assert_ne!(hw87.as_bytes(), sw87_id.as_bytes());
    assert_ne!(
        hw87.fingerprint(),
        sw87_id.fingerprint(),
        "reusing one ML-DSA-87 key across hardware and software must yield distinct pins"
    );
    assert_eq!(hw87.as_bytes().len(), ML_DSA_87_CANONICAL_LEN);
    assert_eq!(sw87_id.as_bytes().len(), ML_DSA_87_CANONICAL_LEN);

    for id in [&hw87, &sw87_id] {
        assert_eq!(
            id.verify(
                cert87.tbs_certificate.as_ref(),
                &cert87.signature_value.data
            ),
            Ok(())
        );
        assert_eq!(
            id.verify_with_tls_scheme(
                0x0906,
                cert87.tbs_certificate.as_ref(),
                &cert87.signature_value.data,
            ),
            Ok(())
        );
    }

    // Cross-check deterministic pure ML-DSA signatures with RustCrypto `ml-dsa`.
    let msg = b"shaman cross-implementation check";
    let sig65 = sw65
        .sign_deterministic_with_context(msg, b"")
        .expect("sign 65");
    let rc_sig65 = RustCryptoMlDsaSig::<MlDsa65>::try_from(sig65.as_slice()).expect("parse 65 sig");
    rc65_sk
        .verifying_key()
        .verify(msg, &rc_sig65)
        .expect("RustCrypto verifies libcrux ML-DSA-65 signature");
    let rc_produced_65 = rc65_sk.sign(msg);
    assert_eq!(id65.verify(msg, &rc_produced_65.encode()), Ok(()));

    let sig87 = sw87
        .sign_deterministic_with_context(msg, b"")
        .expect("sign 87");
    let rc_sig87 = RustCryptoMlDsaSig::<MlDsa87>::try_from(sig87.as_slice()).expect("parse 87 sig");
    rc87_sk
        .verifying_key()
        .verify(msg, &rc_sig87)
        .expect("RustCrypto verifies libcrux ML-DSA-87 signature");
    let rc_produced_87 = rc87_sk.sign(msg);
    assert_eq!(sw87_id.verify(msg, &rc_produced_87.encode()), Ok(()));
}

#[test]
fn rfc10073_composite_vector_certificate_and_signer_match_byte_for_byte() {
    let fixtures = load_fixtures();
    assert_eq!(fixtures.rfc10073.tc_id, "id-MLDSA65-ECDSA-P256-SHA512");

    let message = decode_b64(&fixtures.rfc10073.m_b64);
    let pk_raw = decode_b64(&fixtures.rfc10073.pk_b64);
    let cert_der = decode_b64(&fixtures.rfc10073.x5c_b64);
    let sk_raw = decode_b64(&fixtures.rfc10073.sk_b64);
    let sig_empty_ctx = decode_b64(&fixtures.rfc10073.s_b64);
    let sig_with_ctx = decode_b64(&fixtures.rfc10073.s_with_context_b64);

    assert_eq!(pk_raw.len(), ML_DSA_65_PUBLIC_KEY_LEN + 65);
    let mldsa65_pk: &[u8; ML_DSA_65_PUBLIC_KEY_LEN] = pk_raw[..ML_DSA_65_PUBLIC_KEY_LEN]
        .try_into()
        .expect("1952 bytes");
    let p256_pk = P256PublicKey::from_uncompressed(&pk_raw[ML_DSA_65_PUBLIC_KEY_LEN..])
        .expect("RFC 10073 P-256 point is valid uncompressed on-curve");

    // Cross-check SPKI against the RFC 10073 X.509 certificate.
    let (rest, cert) = X509Certificate::from_der(&cert_der).expect("parse RFC 10073 x5c");
    assert!(rest.is_empty());
    let encoded_spki = encode_composite_spki(mldsa65_pk, p256_pk);
    assert_eq!(encoded_spki.len(), COMPOSITE_SPKI_LEN);
    assert_eq!(encoded_spki.as_slice(), cert.public_key().raw);

    let identity = CanonicalIdentity::from_parts(
        FORMAT_V1,
        IdentityStrategy::Hybrid.to_byte(),
        cert.public_key().raw,
    )
    .expect("decode RFC 10073 hybrid identity");
    assert_eq!(identity.kind(), IdentityKind::HybridMlDsa65EcdsaP256Sha512);
    assert_eq!(
        identity.tls_scheme(),
        TlsSignatureScheme::ShamanCompositeMlDsa65EcdsaP256Sha512
    );
    assert_eq!(identity.as_bytes().len(), COMPOSITE_CANONICAL_LEN);

    // Verify both the published message signature (empty context) and the certificate self-signature.
    assert_eq!(identity.verify(&message, &sig_empty_ctx), Ok(()));
    assert_eq!(
        identity.verify_with_tls_scheme(0xFE01, &message, &sig_empty_ctx),
        Ok(())
    );
    assert_eq!(
        identity.verify(cert.tbs_certificate.as_ref(), &cert.signature_value.data),
        Ok(())
    );

    // RFC 10073 signature with non-empty external context MUST be rejected (Shaman requires empty ctx).
    assert_eq!(
        identity.verify(&message, &sig_with_ctx),
        Err(VerifyError::SignatureVerificationFailed)
    );

    // Reconstruct the RFC 10073 private key (32-byte ML-DSA-65 seed || SEC1 ECPrivateKey DER)
    // and sign through `CompositeSigner` with a P-256 callback, verifying with both
    // `shaman-identity` and independent RustCrypto `ml-dsa` + `p256` + `sha2`.
    let mldsa_seed: [u8; 32] = sk_raw[..32].try_into().expect("32-byte ML-DSA-65 seed");
    let p256_secret = RustCryptoP256SecretKey::from_sec1_der(&sk_raw[32..])
        .expect("RFC 10073 SEC1 ECPrivateKey DER");
    let p256_signing = RustCryptoP256SigningKey::from(&p256_secret);
    let p256_verifying = RustCryptoP256VerifyingKey::from(&p256_signing);
    assert_eq!(
        p256_verifying.to_encoded_point(false).as_bytes(),
        p256_pk.as_uncompressed()
    );

    let composite = CompositeSigner::new(
        SoftwareMlDsa65Signer::from_seed(&mldsa_seed),
        p256_pk,
        move |m_prime| {
            let der: RustCryptoEcdsaDerSig = p256_signing.sign(m_prime);
            Ok(der.as_bytes().to_vec())
        },
    );
    let signer = IdentitySigner::new(composite);
    assert_eq!(signer.identity(), &identity);
    assert_eq!(signer.fingerprint(), identity.fingerprint());

    let produced_sig = signer.sign(&message).expect("composite sign");
    assert!(produced_sig.len() >= COMPOSITE_SIGNATURE_MIN_LEN);
    assert!(produced_sig.len() <= COMPOSITE_SIGNATURE_MAX_LEN);
    assert_eq!(identity.verify(&message, &produced_sig), Ok(()));

    // Independently verify M', ML-DSA-65 half, and ECDSA-P256-SHA256 half with RustCrypto crates.
    let mut expected_m_prime = Vec::new();
    expected_m_prime.extend_from_slice(COMPOSITE_PREFIX);
    expected_m_prime.extend_from_slice(COMPOSITE_LABEL);
    expected_m_prime.push(0x00);
    expected_m_prime.extend_from_slice(&Sha512::digest(&message));
    assert_eq!(
        composite_message_representative(&message).as_slice(),
        expected_m_prime.as_slice()
    );

    let (mldsa_part, ecdsa_part) = produced_sig.split_at(ML_DSA_65_SIGNATURE_LEN);
    let rc_vk = RustCryptoMlDsaVk::<MlDsa65>::new(&(*mldsa65_pk).into());
    let rc_sig = RustCryptoMlDsaSig::<MlDsa65>::try_from(mldsa_part).expect("ML-DSA sig");
    assert!(
        rc_vk.verify_with_context(&expected_m_prime, COMPOSITE_LABEL, &rc_sig),
        "independent ml-dsa must verify composite ML-DSA-65 half with LABEL context"
    );
    let rc_ecdsa_sig = RustCryptoEcdsaDerSig::from_bytes(ecdsa_part).expect("DER ECDSA sig");
    p256_verifying
        .verify(&expected_m_prime, &rc_ecdsa_sig)
        .expect("independent p256 must verify composite ECDSA-P256-SHA256 half over M'");
}

#[test]
fn frozen_rfc_fingerprint_vectors_match_literal_blake3_context() {
    let fixtures = load_fixtures();
    let spki65 = decode_b64(&fixtures.rfc9881.mldsa65_spki_b64);
    let spki87 = decode_b64(&fixtures.rfc9881.mldsa87_spki_b64);
    let cert_comp_der = decode_b64(&fixtures.rfc10073.x5c_b64);
    let (_, cert_comp) = X509Certificate::from_der(&cert_comp_der).expect("RFC 10073 cert");

    let hw87 =
        CanonicalIdentity::from_parts(FORMAT_V1, IdentityStrategy::Hardware.to_byte(), &spki87)
            .expect("RFC 9881 hardware ML-DSA-87");
    let hw65 =
        CanonicalIdentity::from_parts(FORMAT_V1, IdentityStrategy::Hardware.to_byte(), &spki65)
            .expect("RFC 9881 hardware ML-DSA-65");
    let hybrid = CanonicalIdentity::from_parts(
        FORMAT_V1,
        IdentityStrategy::Hybrid.to_byte(),
        cert_comp.public_key().raw,
    )
    .expect("RFC 10073 hybrid");
    let sw87 =
        CanonicalIdentity::from_parts(FORMAT_V1, IdentityStrategy::Software.to_byte(), &spki87)
            .expect("RFC 9881 software ML-DSA-87");

    // Frozen vectors independently computed with BLAKE3 derive-key mode using the
    // literal UTF-8 context `"Shaman identity fingerprint v1"`.
    const LITERAL_CONTEXT: &str = "Shaman identity fingerprint v1";
    assert_eq!(FINGERPRINT_CONTEXT, LITERAL_CONTEXT);

    let frozen = [
        (
            &hw87,
            "87a0dafc7540982d2ca56d9a46931bbd2c587737eca61d401f99f517b7daa73b",
        ),
        (
            &hw65,
            "36a5217180d3d16acfe96e6e0e04052d2fdbdf94acb19b6cd85ab603256b5527",
        ),
        (
            &hybrid,
            "a508794c13316af1198421da02b8d9c92ee05fc274ab7a799577a41058f353d3",
        ),
        (
            &sw87,
            "329a0a8fb1978eed465d37bb7d87a284025b81c05ea450302a938046dc5805e6",
        ),
    ];
    for (identity, expected_hex) in frozen {
        assert_eq!(identity.fingerprint().to_hex(), expected_hex);
        let independent = blake3::derive_key(LITERAL_CONTEXT, identity.as_bytes());
        assert_eq!(identity.fingerprint().as_bytes(), &independent);
        assert_eq!(
            Fingerprint::from_hex(expected_hex),
            Ok(identity.fingerprint())
        );
    }
}

#[test]
fn fingerprint_matches_independent_blake3_derive_key_and_rejects_noncanonical_text() {
    let seed = [0x42u8; 32];
    for signer in testing::all_deterministic_signers(seed) {
        let id = signer.identity();
        let expected_raw = blake3::derive_key("Shaman identity fingerprint v1", id.as_bytes());
        assert_eq!(id.fingerprint().as_bytes(), &expected_raw);

        // Must never equal a legacy raw SPKI BLAKE3 hash.
        let legacy_spki_hash = *blake3::hash(id.spki_der()).as_bytes();
        assert_ne!(id.fingerprint().as_bytes(), &legacy_spki_hash);

        let hex = id.fingerprint().to_hex();
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(Fingerprint::from_hex(&hex), Ok(id.fingerprint()));
        assert_eq!(hex.parse::<Fingerprint>(), Ok(id.fingerprint()));
        assert_eq!(
            Fingerprint::from_slice(id.fingerprint().as_bytes()),
            Ok(id.fingerprint())
        );

        // Uppercase hex MUST be rejected.
        let upper = hex.to_uppercase();
        if upper != hex {
            assert_eq!(
                Fingerprint::from_hex(&upper),
                Err(FingerprintError::InvalidHex)
            );
        }
    }

    assert_eq!(
        Fingerprint::from_hex(""),
        Err(FingerprintError::InvalidLength {
            expected: 64,
            actual: 0
        })
    );
    assert_eq!(
        Fingerprint::from_hex(&"a".repeat(63)),
        Err(FingerprintError::InvalidLength {
            expected: 64,
            actual: 63
        })
    );
    assert_eq!(
        Fingerprint::from_hex(&"a".repeat(65)),
        Err(FingerprintError::InvalidLength {
            expected: 64,
            actual: 65
        })
    );
    assert_eq!(
        Fingerprint::from_hex(&format!(" {} ", "a".repeat(62))),
        Err(FingerprintError::InvalidHex)
    );
    assert_eq!(
        Fingerprint::from_hex(&format!("{}g", "a".repeat(63))),
        Err(FingerprintError::InvalidHex)
    );
    assert_eq!(
        Fingerprint::from_slice(&[0u8; 31]),
        Err(FingerprintError::InvalidLength {
            expected: 32,
            actual: 31
        })
    );
    assert_eq!(
        Fingerprint::from_slice(&[0u8; 33]),
        Err(FingerprintError::InvalidLength {
            expected: 32,
            actual: 33
        })
    );
}

#[test]
fn reusing_one_mldsa87_key_across_hardware_and_software_produces_distinct_pins_and_bound_proofs() {
    let (hw, sw) = testing::reused_ml_dsa_87_pair([0x99; 32]);

    assert_eq!(hw.kind(), IdentityKind::HardwareMlDsa87);
    assert_eq!(sw.kind(), IdentityKind::SoftwareMlDsa87);
    assert_eq!(hw.identity().spki_der(), sw.identity().spki_der());
    assert_eq!(hw.identity().as_bytes()[1], 0x01);
    assert_eq!(sw.identity().as_bytes()[1], 0x03);
    assert_ne!(hw.fingerprint(), sw.fingerprint());

    let msg = b"challenge";
    let hw_sig = hw.sign(msg).expect("sign hardware");
    let sw_sig = sw.sign(msg).expect("sign software");

    // Pinning hardware rejects software identity before verification (WrongPin).
    assert_eq!(
        verify_canonical_identity(
            sw.identity().as_bytes(),
            Some(&hw.fingerprint()),
            Some(0x0906),
            msg,
            &sw_sig,
        ),
        Err(AuthError::WrongPin {
            expected: hw.fingerprint(),
            actual: sw.fingerprint(),
        })
    );
    assert_eq!(
        verify_canonical_identity(
            hw.identity().as_bytes(),
            Some(&sw.fingerprint()),
            Some(0x0906),
            msg,
            &hw_sig,
        ),
        Err(AuthError::WrongPin {
            expected: sw.fingerprint(),
            actual: hw.fingerprint(),
        })
    );

    // When a transcript binds the canonical identity bytes (as TLS leaves and Relay proofs do),
    // changing only the strategy byte invalidates the signature even without a prior pin.
    let hw_bound_msg = [b"bound-transcript:".as_slice(), hw.identity().as_bytes()].concat();
    let sw_bound_msg = [b"bound-transcript:".as_slice(), sw.identity().as_bytes()].concat();
    let hw_bound_sig = hw.sign(&hw_bound_msg).expect("sign bound hw");
    assert_eq!(
        verify_canonical_identity(
            hw.identity().as_bytes(),
            None,
            Some(0x0906),
            &hw_bound_msg,
            &hw_bound_sig,
        ),
        Ok(hw.identity().clone())
    );
    assert_eq!(
        verify_canonical_identity(
            sw.identity().as_bytes(),
            None,
            Some(0x0906),
            &sw_bound_msg,
            &hw_bound_sig,
        ),
        Err(AuthError::FailedProof(
            VerifyError::SignatureVerificationFailed
        ))
    );
}

#[test]
fn all_four_rows_sign_verify_and_cross_check_independently() {
    let seed = [0x11; 32];
    let det_a = testing::all_deterministic_signers(seed);
    let det_b = testing::all_deterministic_signers(seed);
    let det_other = testing::all_deterministic_signers([0x22; 32]);
    let fresh = testing::all_fresh_signers();

    for i in 0..4 {
        assert_eq!(det_a[i].identity(), det_b[i].identity());
        assert_eq!(det_a[i].fingerprint(), det_b[i].fingerprint());
        assert_ne!(det_a[i].fingerprint(), det_other[i].fingerprint());
    }

    let message = b"verify all four canonical identity rows across platforms";
    for signer in det_a.into_iter().chain(fresh) {
        assert_eq!(signer.self_check(b"local probe challenge"), Ok(()));

        let id = signer.identity();
        let decoded = CanonicalIdentity::from_bytes(id.as_bytes()).expect("round-trip decode");
        assert_eq!(&decoded, id);

        let sig = signer.sign(message).expect("sign");
        let verified = verify_canonical_identity(
            id.as_bytes(),
            Some(&id.fingerprint()),
            Some(id.tls_scheme().to_u16()),
            message,
            &sig,
        )
        .expect("verify_canonical_identity");
        assert_eq!(verified, *id);

        // Cross-verify every row with independent RustCrypto libraries.
        match id.public_key_material() {
            PublicKeyMaterial::MlDsa87(pk) => {
                assert_eq!(sig.len(), ML_DSA_87_SIGNATURE_LEN);
                let vk = RustCryptoMlDsaVk::<MlDsa87>::new(&(*pk).into());
                let rc_sig = RustCryptoMlDsaSig::<MlDsa87>::try_from(sig.as_slice()).unwrap();
                vk.verify(message, &rc_sig).expect("independent ML-DSA-87");
            }
            PublicKeyMaterial::MlDsa65(pk) => {
                assert_eq!(sig.len(), ML_DSA_65_SIGNATURE_LEN);
                let vk = RustCryptoMlDsaVk::<MlDsa65>::new(&(*pk).into());
                let rc_sig = RustCryptoMlDsaSig::<MlDsa65>::try_from(sig.as_slice()).unwrap();
                vk.verify(message, &rc_sig).expect("independent ML-DSA-65");
            }
            PublicKeyMaterial::Composite {
                ml_dsa_65,
                p256_uncompressed,
            } => {
                let (mldsa_part, ecdsa_part) = sig.split_at(ML_DSA_65_SIGNATURE_LEN);
                let m_prime = composite_message_representative(message);
                let vk = RustCryptoMlDsaVk::<MlDsa65>::new(&(*ml_dsa_65).into());
                let rc_sig = RustCryptoMlDsaSig::<MlDsa65>::try_from(mldsa_part).unwrap();
                assert!(vk.verify_with_context(&m_prime, COMPOSITE_LABEL, &rc_sig));

                let p256_vk =
                    RustCryptoP256VerifyingKey::from_sec1_bytes(p256_uncompressed).unwrap();
                let rc_ecdsa = RustCryptoEcdsaDerSig::from_bytes(ecdsa_part).unwrap();
                p256_vk.verify(&m_prime, &rc_ecdsa).unwrap();
            }
        }
    }
}

#[test]
fn rejects_unsupported_formats_strategies_algorithms_and_disallowed_combinations() {
    let [hw87, hw65, hybrid, _sw87] = testing::all_deterministic_signers([0x55; 32]);

    // Unsupported format versions.
    for bad_fmt in [0x00, 0x02, 0x7f, 0xff] {
        let mut bytes = hw87.identity().as_bytes().to_vec();
        bytes[0] = bad_fmt;
        let err = CanonicalIdentity::from_bytes(&bytes).unwrap_err();
        assert_eq!(err, DecodeError::UnsupportedFormat(bad_fmt));
        assert!(err.is_unsupported());
        assert!(!err.is_damaged());
        assert_eq!(
            AuthError::from(err),
            AuthError::Unsupported(DecodeError::UnsupportedFormat(bad_fmt))
        );
    }

    // Unsupported strategy bytes.
    for bad_strat in [0x00, 0x04, 0x10, 0xff] {
        let mut bytes = hw87.identity().as_bytes().to_vec();
        bytes[1] = bad_strat;
        let err = CanonicalIdentity::from_bytes(&bytes).unwrap_err();
        assert_eq!(err, DecodeError::UnsupportedStrategy(bad_strat));
        assert!(err.is_unsupported());
    }

    // All five disallowed (strategy, algorithm) pairings.
    let disallowed = [
        (
            IdentityStrategy::Hardware,
            hybrid.identity().spki_der(),
            IdentityAlgorithm::MlDsa65EcdsaP256Sha512,
        ),
        (
            IdentityStrategy::Hybrid,
            hw87.identity().spki_der(),
            IdentityAlgorithm::MlDsa87,
        ),
        (
            IdentityStrategy::Hybrid,
            hw65.identity().spki_der(),
            IdentityAlgorithm::MlDsa65,
        ),
        (
            IdentityStrategy::Software,
            hw65.identity().spki_der(),
            IdentityAlgorithm::MlDsa65,
        ),
        (
            IdentityStrategy::Software,
            hybrid.identity().spki_der(),
            IdentityAlgorithm::MlDsa65EcdsaP256Sha512,
        ),
    ];
    for (strategy, spki, alg) in disallowed {
        let err = CanonicalIdentity::from_spki(strategy, spki).unwrap_err();
        assert_eq!(
            err,
            DecodeError::UnsupportedCombination {
                strategy,
                algorithm: alg,
            }
        );
        assert!(err.is_unsupported());
    }

    // Legacy standalone P-256 SPKI (valid DER, unsupported algorithm).
    let p256_sk = RustCryptoP256SecretKey::from_slice(&[7u8; 32]).unwrap();
    let p256_spki = p256_sk.public_key().to_public_key_der().unwrap();
    for strategy in [
        IdentityStrategy::Hardware,
        IdentityStrategy::Hybrid,
        IdentityStrategy::Software,
    ] {
        let err = CanonicalIdentity::from_spki(strategy, p256_spki.as_bytes()).unwrap_err();
        assert_eq!(err, DecodeError::UnsupportedAlgorithm);
        assert!(err.is_unsupported());
    }

    // Legacy Ed25519 SPKI (OID 1.3.101.112 + 32-byte key, valid DER, unsupported algorithm).
    let ed25519_spki: Vec<u8> = [
        &[
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ][..],
        &[0xaa; 32],
    ]
    .concat();
    assert_eq!(
        CanonicalIdentity::from_spki(IdentityStrategy::Software, &ed25519_spki),
        Err(DecodeError::UnsupportedAlgorithm)
    );

    // ML-DSA-44 OID (2.16.840.1.101.3.4.3.17, not in Shaman's table) -> UnsupportedAlgorithm.
    let mut mldsa44_spki = hw65.identity().spki_der().to_vec();
    mldsa44_spki[16] = 0x11; // last arc 18 -> 17
    assert_eq!(
        CanonicalIdentity::from_spki(IdentityStrategy::Hardware, &mldsa44_spki),
        Err(DecodeError::UnsupportedAlgorithm)
    );
}

#[test]
fn rejects_noncanonical_der_trailing_bytes_truncation_parameters_and_invalid_points() {
    let [hw87, hw65, hybrid, _sw87] = testing::all_deterministic_signers([0x66; 32]);

    // Empty and truncated headers.
    for short in [
        &[][..],
        &[FORMAT_V1][..],
        &[FORMAT_V1, IdentityStrategy::Hardware.to_byte()][..],
    ] {
        let err = CanonicalIdentity::from_bytes(short).unwrap_err();
        assert_eq!(err, DecodeError::Damaged(DamageReason::Truncated));
        assert!(err.is_damaged());
        assert_eq!(
            AuthError::from(err),
            AuthError::Damaged(DecodeError::Damaged(DamageReason::Truncated))
        );
    }

    for signer in [&hw87, &hw65, &hybrid] {
        let full = signer.identity().as_bytes();

        // Trailing bytes.
        let mut with_trailing = full.to_vec();
        with_trailing.push(0x00);
        assert_eq!(
            CanonicalIdentity::from_bytes(&with_trailing),
            Err(DecodeError::Damaged(DamageReason::TrailingBytes))
        );

        // Truncated by 1 byte.
        assert_eq!(
            CanonicalIdentity::from_bytes(&full[..full.len() - 1]),
            Err(DecodeError::Damaged(DamageReason::Truncated))
        );

        // Non-zero unused bits in BIT STRING (last byte of key cleared so DER bit rule passes,
        // exercising the explicit NonZeroUnusedBits check).
        let mut non_zero_unused = full.to_vec();
        let bit_string_unused_idx = match signer.kind() {
            IdentityKind::HybridMlDsa65EcdsaP256Sha512 => 2 + 20,
            _ => 2 + 21,
        };
        non_zero_unused[bit_string_unused_idx] = 1;
        *non_zero_unused.last_mut().unwrap() &= !0x01;
        assert_eq!(
            CanonicalIdentity::from_bytes(&non_zero_unused),
            Err(DecodeError::Damaged(DamageReason::NonZeroUnusedBits))
        );

        // Indefinite outer SEQUENCE length (BER, forbidden in DER).
        let mut indefinite = full.to_vec();
        indefinite[3] = 0x80;
        assert_eq!(
            CanonicalIdentity::from_bytes(&indefinite),
            Err(DecodeError::Damaged(DamageReason::NonCanonicalDer))
        );
    }

    // Non-minimal DER length encoding: 3-byte length with leading zero (`0x83 0x00 0x07 0xb2`).
    let spki65 = hw65.identity().spki_der();
    let mut non_minimal_outer = Vec::new();
    non_minimal_outer.push(FORMAT_V1);
    non_minimal_outer.push(IdentityStrategy::Hardware.to_byte());
    non_minimal_outer.extend_from_slice(&[0x30, 0x83, 0x00, 0x07, 0xb2]);
    non_minimal_outer.extend_from_slice(&spki65[4..]);
    assert_eq!(
        CanonicalIdentity::from_bytes(&non_minimal_outer),
        Err(DecodeError::Damaged(DamageReason::NonCanonicalDer))
    );

    // Non-minimal short length encoded in long form (`0x81 0x0b` for AlgorithmIdentifier).
    let mut non_minimal_alg = Vec::new();
    non_minimal_alg.push(FORMAT_V1);
    non_minimal_alg.push(IdentityStrategy::Hardware.to_byte());
    non_minimal_alg.extend_from_slice(&[0x30, 0x82, 0x07, 0xb3]); // +1 outer length
    non_minimal_alg.extend_from_slice(&[0x30, 0x81, 0x0b]); // non-minimal AlgId len
    non_minimal_alg.extend_from_slice(&spki65[6..]);
    assert_eq!(
        CanonicalIdentity::from_bytes(&non_minimal_alg),
        Err(DecodeError::Damaged(DamageReason::NonCanonicalDer))
    );

    // AlgorithmIdentifier with NULL parameters (`05 00`) MUST be rejected (RFC 9881 / 10073).
    let mut with_null_params = Vec::new();
    with_null_params.push(FORMAT_V1);
    with_null_params.push(IdentityStrategy::Hardware.to_byte());
    with_null_params.extend_from_slice(&[0x30, 0x82, 0x07, 0xb4]); // +2 outer length
    with_null_params.extend_from_slice(&[0x30, 0x0d]); // AlgId len 11 + 2
    with_null_params.extend_from_slice(&spki65[6..17]); // OID id-ml-dsa-65
    with_null_params.extend_from_slice(&[0x05, 0x00]); // forbidden NULL parameter
    with_null_params.extend_from_slice(&spki65[17..]); // BIT STRING
    assert_eq!(
        CanonicalIdentity::from_bytes(&with_null_params),
        Err(DecodeError::Damaged(
            DamageReason::UnexpectedAlgorithmParameters
        ))
    );

    // Composite SPKI missing P-256 half (only 1952 bytes in BIT STRING).
    let composite_spki = hybrid.identity().spki_der();
    let mut missing_p256 = Vec::new();
    missing_p256.push(FORMAT_V1);
    missing_p256.push(IdentityStrategy::Hybrid.to_byte());
    missing_p256.extend_from_slice(&[0x30, 0x82, 0x07, 0xb1]); // 12 + 5 + 1952 = 1969 = 0x07b1
    missing_p256.extend_from_slice(&composite_spki[4..16]); // composite AlgId (12 bytes)
    missing_p256.extend_from_slice(&[0x03, 0x82, 0x07, 0xa1, 0x00]); // BIT STRING 1953 bytes
    missing_p256.extend_from_slice(&composite_spki[21..21 + ML_DSA_65_PUBLIC_KEY_LEN]);
    assert_eq!(
        CanonicalIdentity::from_bytes(&missing_p256),
        Err(DecodeError::Damaged(DamageReason::WrongPublicKeyLength))
    );

    // Composite SPKI with swapped component order (`P256 || MLDSA65`) fails point check.
    let mut swapped_composite = hybrid.identity().as_bytes().to_vec();
    let payload_start = 2 + 21;
    let payload_copy = swapped_composite[payload_start..].to_vec();
    swapped_composite[payload_start..payload_start + 65]
        .copy_from_slice(&payload_copy[ML_DSA_65_PUBLIC_KEY_LEN..]);
    swapped_composite[payload_start + 65..]
        .copy_from_slice(&payload_copy[..ML_DSA_65_PUBLIC_KEY_LEN]);
    assert!(matches!(
        CanonicalIdentity::from_bytes(&swapped_composite),
        Err(DecodeError::Damaged(DamageReason::InvalidP256Point(_)))
    ));

    // Invalid P-256 points inside composite SPKI.
    let p256_offset = 2 + 21 + ML_DSA_65_PUBLIC_KEY_LEN;
    // 1. Compressed tag 0x02 / 0x03 / hybrid 0x06 / infinity 0x00
    for bad_tag in [0x00, 0x02, 0x03, 0x06, 0x07] {
        let mut mutated = hybrid.identity().as_bytes().to_vec();
        mutated[p256_offset] = bad_tag;
        assert_eq!(
            CanonicalIdentity::from_bytes(&mutated),
            Err(DecodeError::Damaged(DamageReason::InvalidP256Point(
                P256PointError::NotUncompressed
            )))
        );
    }
    // 2. Off-curve point (flip LSB of Y coordinate).
    let mut off_curve = hybrid.identity().as_bytes().to_vec();
    *off_curve.last_mut().unwrap() ^= 0x01;
    assert_eq!(
        CanonicalIdentity::from_bytes(&off_curve),
        Err(DecodeError::Damaged(DamageReason::InvalidP256Point(
            P256PointError::NotOnCurve
        )))
    );
    assert!(RustCryptoP256PublicKey::from_sec1_bytes(&off_curve[p256_offset..]).is_err());

    // 3. Coordinate == p (out of field range [0, p)) for both x and y.
    let p_be: [u8; 32] = [
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff,
    ];
    let mut x_eq_p = hybrid.identity().as_bytes().to_vec();
    x_eq_p[p256_offset + 1..p256_offset + 33].copy_from_slice(&p_be);
    assert_eq!(
        CanonicalIdentity::from_bytes(&x_eq_p),
        Err(DecodeError::Damaged(DamageReason::InvalidP256Point(
            P256PointError::CoordinateOutOfRange
        )))
    );
    assert!(RustCryptoP256PublicKey::from_sec1_bytes(&x_eq_p[p256_offset..]).is_err());

    let mut y_eq_p = hybrid.identity().as_bytes().to_vec();
    y_eq_p[p256_offset + 33..p256_offset + 65].copy_from_slice(&p_be);
    assert_eq!(
        CanonicalIdentity::from_bytes(&y_eq_p),
        Err(DecodeError::Damaged(DamageReason::InvalidP256Point(
            P256PointError::CoordinateOutOfRange
        )))
    );
    assert!(RustCryptoP256PublicKey::from_sec1_bytes(&y_eq_p[p256_offset..]).is_err());

    // 4. All-zero coordinates (0, 0) not on P-256 curve.
    let mut zero_xy = hybrid.identity().as_bytes().to_vec();
    zero_xy[p256_offset + 1..].fill(0);
    assert_eq!(
        CanonicalIdentity::from_bytes(&zero_xy),
        Err(DecodeError::Damaged(DamageReason::InvalidP256Point(
            P256PointError::NotOnCurve
        )))
    );

    // 5. Mutating a single byte of the ML-DSA key material changes the fingerprint.
    let mut flipped_ml = hw87.identity().as_bytes().to_vec();
    flipped_ml[2 + 22] ^= 0x01;
    let flipped_id = CanonicalIdentity::from_bytes(&flipped_ml).expect("valid ML-DSA-87");
    assert_ne!(flipped_id.fingerprint(), hw87.fingerprint());

    // 5b. Mutating only the ML-DSA-65 half OR only the P-256 half of a valid `02 hybrid`
    // identity yields distinct fingerprints.
    let mut hybrid_flipped_mldsa = hybrid.identity().as_bytes().to_vec();
    hybrid_flipped_mldsa[2 + 21] ^= 0x01;
    let hybrid_mldsa_changed =
        CanonicalIdentity::from_bytes(&hybrid_flipped_mldsa).expect("valid mutated ML-DSA half");
    assert_ne!(hybrid_mldsa_changed.fingerprint(), hybrid.fingerprint());

    let other_hybrid =
        testing::deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x99; 32]);
    let PublicKeyMaterial::Composite {
        ml_dsa_65: orig_mldsa65,
        ..
    } = hybrid.identity().public_key_material()
    else {
        unreachable!();
    };
    let PublicKeyMaterial::Composite {
        p256_uncompressed: other_p256,
        ..
    } = other_hybrid.identity().public_key_material()
    else {
        unreachable!();
    };
    let hybrid_p256_changed = CanonicalIdentity::hybrid(
        orig_mldsa65,
        P256PublicKey::from_uncompressed(other_p256).expect("valid alternate P-256 point"),
    );
    assert_ne!(hybrid_p256_changed.fingerprint(), hybrid.fingerprint());
    assert_ne!(
        hybrid_p256_changed.fingerprint(),
        hybrid_mldsa_changed.fingerprint()
    );

    // 5c. Under format 0x01, unknown strategy tags paired with truncated, non-DER, or
    // trailing-byte SPKIs classify as Damaged rather than UnsupportedStrategy.
    assert_eq!(
        CanonicalIdentity::from_bytes(&[FORMAT_V1, 0x04]),
        Err(DecodeError::Damaged(DamageReason::Truncated))
    );
    assert_eq!(
        CanonicalIdentity::from_bytes(&[FORMAT_V1, 0x04, 0xde, 0xad, 0xbe, 0xef]),
        Err(DecodeError::Damaged(DamageReason::NonCanonicalDer))
    );
    let mut unknown_strat_with_trailing = hw87.identity().as_bytes().to_vec();
    unknown_strat_with_trailing[1] = 0x04;
    unknown_strat_with_trailing.push(0x00);
    assert_eq!(
        CanonicalIdentity::from_bytes(&unknown_strat_with_trailing),
        Err(DecodeError::Damaged(DamageReason::TrailingBytes))
    );

    // 6. AlgorithmIdentifier with NULL parameters on composite SPKI is also rejected.
    let mut composite_null = Vec::new();
    composite_null.push(FORMAT_V1);
    composite_null.push(IdentityStrategy::Hybrid.to_byte());
    composite_null.extend_from_slice(&[0x30, 0x82, 0x07, 0xf4]); // 2034 + 2 = 2036
    composite_null.extend_from_slice(&[0x30, 0x0c]); // AlgId len 10 + 2
    composite_null.extend_from_slice(&composite_spki[6..16]); // composite OID
    composite_null.extend_from_slice(&[0x05, 0x00]); // forbidden NULL parameter
    composite_null.extend_from_slice(&composite_spki[16..]); // BIT STRING
    assert_eq!(
        CanonicalIdentity::from_bytes(&composite_null),
        Err(DecodeError::Damaged(
            DamageReason::UnexpectedAlgorithmParameters
        ))
    );

    // 7. Non-canonical OID subidentifier (leading 0x80) is Damaged, not UnsupportedAlgorithm.
    let bad_oid_spki = [
        FORMAT_V1,
        IdentityStrategy::Hardware.to_byte(),
        0x30,
        0x0d,
        0x30,
        0x05,
        0x06,
        0x03,
        0x2b,
        0x80,
        0x01,
        0x03,
        0x04,
        0x00,
        0x01,
        0x02,
        0x03,
    ];
    assert_eq!(
        CanonicalIdentity::from_bytes(&bad_oid_spki),
        Err(DecodeError::Damaged(DamageReason::NonCanonicalDer))
    );
}

#[test]
fn rejects_signature_mutations_stripping_half_substitution_non_strict_der_and_legacy_schemes() {
    let [hw87, hw65, hybrid_a, sw87] = testing::all_deterministic_signers([0x77; 32]);
    let hybrid_b =
        testing::deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x88; 32]);
    let msg = b"authenticate this exact message";

    // Mutate message or signature bit on every row.
    for signer in [&hw87, &hw65, &hybrid_a, &sw87] {
        let sig = signer.sign(msg).expect("sign");
        let id = signer.identity();

        let mut bad_msg = msg.to_vec();
        bad_msg[0] ^= 0x01;
        assert_eq!(
            id.verify(&bad_msg, &sig),
            Err(VerifyError::SignatureVerificationFailed)
        );

        for pos in [0, sig.len() / 2, sig.len() - 1] {
            let mut bad_sig = sig.clone();
            bad_sig[pos] ^= 0x01;
            assert!(id.verify(msg, &bad_sig).is_err());
        }

        // Legacy TLS signature schemes MUST always be rejected.
        for legacy_scheme in [
            0x0403u16, // ECDSA_NISTP256_SHA256
            0x0503,    // ECDSA_NISTP384_SHA384
            0x0807,    // ED25519
            0x0804,    // RSA_PSS_RSAE_SHA256
            0x0401,    // RSA_PKCS1_SHA256
            0x0000,
        ] {
            assert_eq!(
                id.verify_with_tls_scheme(legacy_scheme, msg, &sig),
                Err(VerifyError::SchemeMismatch {
                    expected: id.tls_scheme(),
                    actual: legacy_scheme,
                })
            );
        }

        // Wrong PQ TLS signature schemes MUST also be rejected.
        for other_scheme in TlsSignatureScheme::ALL {
            if other_scheme != id.tls_scheme() {
                assert_eq!(
                    id.verify_with_tls_scheme(other_scheme.to_u16(), msg, &sig),
                    Err(VerifyError::SchemeMismatch {
                        expected: id.tls_scheme(),
                        actual: other_scheme.to_u16(),
                    })
                );
            }
        }
    }

    // Hybrid stripping & half-substitution tests.
    let sig_a = hybrid_a.sign(msg).expect("sign hybrid A");
    let sig_b = hybrid_b.sign(msg).expect("sign hybrid B");
    let (mldsa_a, ecdsa_a) = sig_a.split_at(ML_DSA_65_SIGNATURE_LEN);
    let (mldsa_b, ecdsa_b) = sig_b.split_at(ML_DSA_65_SIGNATURE_LEN);

    // Strip ECDSA half (send only ML-DSA-65).
    assert!(matches!(
        hybrid_a.identity().verify(msg, mldsa_a),
        Err(VerifyError::InvalidSignatureLength { .. })
    ));
    // Strip ML-DSA half (send only ECDSA).
    assert!(matches!(
        hybrid_a.identity().verify(msg, ecdsa_a),
        Err(VerifyError::InvalidSignatureLength { .. })
    ));
    // Substitute ML-DSA half from B while keeping A's valid ECDSA half.
    let swapped_mldsa = [mldsa_b, ecdsa_a].concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &swapped_mldsa),
        Err(VerifyError::SignatureVerificationFailed)
    );
    // Substitute ECDSA half from B while keeping A's valid ML-DSA half.
    let swapped_ecdsa = [mldsa_a, ecdsa_b].concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &swapped_ecdsa),
        Err(VerifyError::SignatureVerificationFailed)
    );

    // Cross-context stripping: composite ML-DSA-65 half MUST NOT verify as standalone HardwareMlDsa65
    // even if someone constructs a HardwareMlDsa65 identity from the exact same ML-DSA-65 key!
    let PublicKeyMaterial::Composite { ml_dsa_65, .. } = hybrid_a.identity().public_key_material()
    else {
        unreachable!();
    };
    let standalone_same_65 = CanonicalIdentity::hardware_ml_dsa_65(ml_dsa_65);
    assert_eq!(
        standalone_same_65.verify(msg, mldsa_a),
        Err(VerifyError::SignatureVerificationFailed)
    );
    assert_eq!(
        standalone_same_65.verify(&composite_message_representative(msg), mldsa_a),
        Err(VerifyError::SignatureVerificationFailed),
        "even over M', standalone ML-DSA-65 uses empty context while composite uses LABEL"
    );

    // Alternate / non-strict DER ECDSA encodings in hybrid signature MUST be rejected.
    // 1. Trailing byte appended after strict DER ECDSA signature.
    let mut trailing_ecdsa = sig_a.clone();
    trailing_ecdsa.push(0x00);
    if trailing_ecdsa.len() <= COMPOSITE_SIGNATURE_MAX_LEN {
        assert_eq!(
            hybrid_a.identity().verify(msg, &trailing_ecdsa),
            Err(VerifyError::MalformedSignature)
        );
    }

    // 2. Non-minimal long-form SEQUENCE length (`30 81 <len> ...`).
    let mut long_form_ecdsa = Vec::with_capacity(ecdsa_a.len() + 1);
    long_form_ecdsa.push(0x30);
    long_form_ecdsa.push(0x81);
    long_form_ecdsa.extend_from_slice(&ecdsa_a[1..]);
    let non_strict_long = [mldsa_a, &long_form_ecdsa].concat();
    if non_strict_long.len() <= COMPOSITE_SIGNATURE_MAX_LEN {
        assert_eq!(
            hybrid_a.identity().verify(msg, &non_strict_long),
            Err(VerifyError::MalformedSignature)
        );
    }

    // 3. Raw 64-byte IEEE P1363 (r || s) instead of DER.
    let raw_rs = [mldsa_a, &[0x44u8; 64]].concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &raw_rs),
        Err(VerifyError::MalformedSignature)
    );

    // 4. DER with r = 0 or s = 0 (`30 06 02 01 00 02 01 01` - also minimal length 8).
    let zero_r = [mldsa_a, &[0x30, 0x06, 0x02, 0x01, 0x00, 0x02, 0x01, 0x01]].concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &zero_r),
        Err(VerifyError::MalformedSignature)
    );
    let zero_s = [mldsa_a, &[0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x00]].concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &zero_s),
        Err(VerifyError::MalformedSignature)
    );

    // 4b. DER with r = n (P-256 group order) or s = n MUST be rejected.
    let p256_n_der_int: [u8; 35] = [
        0x02, 0x21, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca,
        0xc2, 0xfc, 0x63, 0x25, 0x51,
    ];
    let mut r_eq_n_ecdsa = Vec::new();
    r_eq_n_ecdsa.extend_from_slice(&[0x30, (35 + 3) as u8]);
    r_eq_n_ecdsa.extend_from_slice(&p256_n_der_int);
    r_eq_n_ecdsa.extend_from_slice(&[0x02, 0x01, 0x01]);
    assert_eq!(
        hybrid_a
            .identity()
            .verify(msg, &[mldsa_a, &r_eq_n_ecdsa].concat()),
        Err(VerifyError::MalformedSignature)
    );

    // 5. DER with redundant leading zero on positive small INTEGER (`02 02 00 01`).
    let redundant_zero = [
        mldsa_a,
        &[0x30, 0x07, 0x02, 0x02, 0x00, 0x01, 0x02, 0x01, 0x01],
    ]
    .concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &redundant_zero),
        Err(VerifyError::MalformedSignature)
    );

    // 6. DER with negative INTEGER (`02 01 80`).
    let negative_int = [mldsa_a, &[0x30, 0x06, 0x02, 0x01, 0x80, 0x02, 0x01, 0x01]].concat();
    assert_eq!(
        hybrid_a.identity().verify(msg, &negative_int),
        Err(VerifyError::MalformedSignature)
    );

    // 7. Over-limit signature (3382 bytes).
    let oversized = vec![0u8; COMPOSITE_SIGNATURE_MAX_LEN + 1];
    assert_eq!(
        hybrid_a.identity().verify(msg, &oversized),
        Err(VerifyError::InvalidSignatureLength {
            expected_min: COMPOSITE_SIGNATURE_MIN_LEN,
            expected_max: COMPOSITE_SIGNATURE_MAX_LEN,
            actual: COMPOSITE_SIGNATURE_MAX_LEN + 1,
        })
    );

    // 8. Pure ML-DSA-65 (over raw M) or classical ECDSA-P256 (over raw M) stuffed into a
    // composite signature for the same keypair MUST be rejected.
    let mldsa_seed = [0x19u8; 32];
    let p256_sk = RustCryptoP256SecretKey::from_slice(&[0x29u8; 32]).unwrap();
    let p256_signing = RustCryptoP256SigningKey::from(&p256_sk);
    let p256_pub = P256PublicKey::from_uncompressed(
        RustCryptoP256VerifyingKey::from(&p256_signing)
            .to_encoded_point(false)
            .as_bytes(),
    )
    .unwrap();
    let sw65 = SoftwareMlDsa65Signer::from_seed(&mldsa_seed);
    let pure_mldsa65_sig = sw65.sign_pure(msg).unwrap();
    let raw_msg_ecdsa: RustCryptoEcdsaDerSig = p256_signing.sign(msg);

    let p256_for_cb = p256_signing.clone();
    let hybrid_same = IdentitySigner::new(CompositeSigner::new(
        SoftwareMlDsa65Signer::from_seed(&mldsa_seed),
        p256_pub,
        move |m_prime| {
            let der: RustCryptoEcdsaDerSig = p256_for_cb.sign(m_prime);
            Ok(der.as_bytes().to_vec())
        },
    ));
    let valid_composite = hybrid_same.sign(msg).unwrap();
    let (valid_mldsa_half, valid_ecdsa_half) = valid_composite.split_at(ML_DSA_65_SIGNATURE_LEN);

    // Pure ML-DSA-65 half + valid composite ECDSA half -> rejected.
    assert_eq!(
        hybrid_same.identity().verify(
            msg,
            &[pure_mldsa65_sig.as_slice(), valid_ecdsa_half].concat()
        ),
        Err(VerifyError::SignatureVerificationFailed)
    );
    // Valid composite ML-DSA-65 half + classical ECDSA over raw M (not M') -> rejected.
    assert_eq!(
        hybrid_same
            .identity()
            .verify(msg, &[valid_mldsa_half, raw_msg_ecdsa.as_bytes()].concat()),
        Err(VerifyError::SignatureVerificationFailed)
    );
    // Classical standalone P-256 signature rejected on every canonical identity row.
    for signer in [&hw87, &hw65, &hybrid_a, &sw87] {
        assert!(matches!(
            signer.identity().verify(msg, raw_msg_ecdsa.as_bytes()),
            Err(VerifyError::InvalidSignatureLength { .. })
        ));
    }
}

#[test]
fn opaque_signers_propagate_transient_and_permanent_errors_and_catch_bad_callbacks() {
    let mldsa65 = SoftwareMlDsa65Signer::from_seed(&[0x33; 32]);
    let p256_sk = RustCryptoP256SecretKey::from_slice(&[0x44; 32]).unwrap();
    let p256_spki = p256_sk.public_key().to_public_key_der().unwrap();
    let p256_pub = P256PublicKey::from_spki_der(p256_spki.as_bytes()).expect("valid P-256 SPKI");
    assert_eq!(p256_pub.to_spki_der().as_slice(), p256_spki.as_bytes());

    // Transient hardware error (e.g. device locked) is preserved as Transient.
    let locked = IdentitySigner::new(CompositeSigner::new(
        SoftwareMlDsa65Signer::from_seed(&[0x33; 32]),
        p256_pub,
        |_| Err(SignError::transient("device locked")),
    ));
    let err = locked.sign(b"hello").unwrap_err();
    assert!(err.is_transient());
    assert!(!err.is_permanent());
    assert_eq!(err.message(), "device locked");

    // Hardware callback returning malformed DER fails permanently in CompositeSigner.
    let bad_der = IdentitySigner::new(CompositeSigner::new(mldsa65, p256_pub, |_| {
        Ok(vec![0xde, 0xad, 0xbe, 0xef])
    }));
    let err = bad_der.sign(b"hello").unwrap_err();
    assert!(err.is_permanent());

    // CallbackSigner rejects wrong-length output from an external bridge.
    let sw87 = SoftwareMlDsa87Signer::from_seed(&[0xaa; 32]);
    let hw87_id = CanonicalIdentity::hardware_ml_dsa_87(sw87.public_key_bytes());
    let short_cb = IdentitySigner::new(CallbackSigner::new(hw87_id.clone(), |_| Ok(vec![0; 10])));
    assert!(short_cb.sign(b"hello").unwrap_err().is_permanent());

    // CallbackSigner with a hybrid identity rejects a valid-length response whose ECDSA tail is not strict DER.
    let hybrid_id = CanonicalIdentity::hybrid(
        SoftwareMlDsa65Signer::from_seed(&[0xbb; 32]).public_key_bytes(),
        p256_pub,
    );
    let bad_tail_cb = IdentitySigner::new(CallbackSigner::new(hybrid_id, |_| {
        Ok(vec![0x42u8; ML_DSA_65_SIGNATURE_LEN + 64])
    }));
    assert!(bad_tail_cb.sign(b"hello").unwrap_err().is_permanent());

    // Self-check catches a callback returning valid-length garbage.
    let garbage_cb = IdentitySigner::new(CallbackSigner::new(hw87_id, |_| {
        Ok(vec![0u8; ML_DSA_87_SIGNATURE_LEN])
    }));
    assert_eq!(
        garbage_cb.self_check(b"probe"),
        Err(SelfCheckError::Verify(
            VerifyError::SignatureVerificationFailed
        ))
    );

    // Debug output stays opaque (contains fingerprint, never raw key dumps).
    let debug = format!("{locked:?}");
    assert!(debug.contains(&locked.fingerprint().to_hex()));
    assert!(debug.len() < 256);
}
